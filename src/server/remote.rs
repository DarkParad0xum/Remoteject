//! Datenbank auf dem Remoteject-Server. `RemoteStore` umhüllt einen `FileStore` auf einer
//! Cache-Kopie im Datenordner und führt jede Änderung als Sperren, Neuestes holen, Ändern,
//! Hochladen, Entsperren aus. Ohne Server öffnet die Cache-Kopie nur lesend.
//!
//! Öffnen braucht keine
//! Sperre und keinen Upload (die Anmeldung schreibt nichts in die Datei, außer sie muss das
//! OTP-Geheimnis für den Server neu verpacken, den eigenen Box-Schlüssel signieren, wenn er
//! unsigniert ist, oder als Administrator einen vorgemerkten Ordnerschlüssel erneuern, der sich
//! jetzt erneuern lässt; jeweils nur, wenn nötig), ein neuer Stand wird
//! per `DbFile::replace_from` in die offene Cache-Kopie übernommen, und es gibt den Modus nur
//! lesend ohne Server.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ed25519_dalek::SigningKey;

use super::client::{cert_refusal_text, HttpRemote, LastLogins, OldVersion, OtpInput, Secret, ServerTarget};

use crate::dbfile::crypto::{self, SecretKey};
use crate::dbfile::file::{from_hex, to_hex, Account, AccountState, DbFile, Login, Required, Role};
use crate::dbfile::local::LocalState;
use crate::dbfile::store::{Edit, FileStore};
use crate::dbreg::NAME_KEY;
use crate::fault::{Fault, Kind};
use crate::i18n::{t, tf};
use crate::model::*;
use crate::store::{BgState, CatchUp, FileOps, Poll, RemoteOps, Store};

mod bg;

/// Abstand der Abfragen beim Server in Sekunden
pub const POLL_SECS: u64 = 60;
/// So lange wartet Speichern höchstens auf die Sperre eines anderen Kontos
pub const LOCK_WAIT_SECS: u64 = 10;

/// Der Server ist zu alt, um pausierte Konten abzuweisen (`HttpRemote::can_pause`).
pub fn no_pause_text() -> &'static str {
    t(
        "Der Remoteject-Server kennt pausierte Konten noch nicht und ließe sie weiter herein. Bitte erst den Server aktualisieren.",
        "The Remoteject server does not know paused accounts yet and would still let them in. Please update the server first.",
    )
}

/// Meldung, wenn es die offene Datenbank `name` auf dem Server nicht mehr gibt.
pub fn gone_text(name: &str) -> String {
    tf(
        "Die Datenbank {} gibt es auf dem Server nicht mehr. Die Kopie auf diesem PC bleibt nur lesend offen.",
        "The database {} no longer exists on the server. The copy on this PC stays open read-only.",
        &[name],
    )
}

/// Erste 16 Hex-Zeichen des SHA-256 der Server-Adresse.
fn url_key(url: &str) -> String {
    to_hex(&crypto::sha256_plain(url.as_bytes()))[..16].to_string()
}

/// Cache-Kopie einer Server-Datenbank: `<data_dir>\cache\<hash>.rdpdb`, die verschlüsselte
/// Datei selbst.
pub fn cache_path(data_dir: &Path, url: &str) -> PathBuf {
    data_dir.join("cache").join(format!("{}.rdpdb", url_key(url)))
}

/// Rückspiel-Stand zur Cache-Kopie: `<data_dir>\cache\<hash>.stand.json`.
pub fn stand_path(data_dir: &Path, url: &str) -> PathBuf {
    data_dir.join("cache").join(format!("{}.stand.json", url_key(url)))
}

/// Nach dem Umzug auf den Server: `file`, eben als Revision `rev` hochgeladen, wird die
/// Cache-Kopie von `url` (umbenannt, also im Cache-Ordner anlegen), dazu der Rückspiel-Stand.
/// Prüft dabei, dass sie sich mit dem Kontoschlüssel öffnen lässt.
pub fn adopt_upload(data_dir: &Path, url: &str, file: &Path, user: &str, kek: &SecretKey, rev: &str) -> Result<(), Fault> {
    let place = Place::new(url, data_dir, user, kek);
    let cache = place.cache();
    std::fs::rename(file, &cache).map_err(|err| format!("{} {}: {err}", t("Datei nicht schreibbar:", "File not writable:"), cache.display()))?;
    let f = DbFile::open_with_kek(&cache, user, kek)?;
    place.remember(&f, rev);
    Ok(())
}

/// Löscht eine Temp-Datei samt Journal.
fn remove_temp(p: &Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(p.with_extension("tmp-journal"));
}

/// Neuester Protokolleintrag, den dieser PC von der Server-Datenbank gesehen hat, und die
/// Revision am Server, der die Cache-Kopie entspricht.
struct Stand {
    seq: i64,
    hash: Vec<u8>,
    revision: String,
}

fn read_stand(p: &Path) -> Option<Stand> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
    Some(Stand {
        seq: v["seq"].as_i64()?,
        hash: from_hex(v["hash"].as_str()?)?,
        revision: v["revision"].as_str().unwrap_or("").to_string(),
    })
}

/// Protokollkopf und Fingerabdruck von `user_prefs` (`RemoteStore::written_mark`).
type WrittenMark = (Option<(i64, Vec<u8>)>, Option<Vec<u8>>);

/// Wo und als wer die Datenbank liegt; geht auch an den Hintergrund-Thread (als Kopie).
#[derive(Clone)]
struct Place {
    url: String,
    data_dir: PathBuf,
    user: String,
    /// Kontoschlüssel; wechselt mit dem eigenen Kennwort oder der Schlüsseldatei (`set_kek`)
    kek: RefCell<SecretKey>,
}

impl Place {
    fn new(url: &str, data_dir: &Path, user: &str, kek: &SecretKey) -> Place {
        Place { url: url.to_string(), data_dir: data_dir.to_path_buf(), user: user.to_string(), kek: RefCell::new(kek.clone()) }
    }

    fn kek(&self) -> SecretKey {
        self.kek.borrow().clone()
    }

    /// Neuer Kontoschlüssel, erst nach gelungenem Upload des Wechsels.
    fn set_kek(&self, kek: SecretKey) {
        *self.kek.borrow_mut() = kek;
    }

    fn cache(&self) -> PathBuf {
        cache_path(&self.data_dir, &self.url)
    }

    fn stand(&self) -> PathBuf {
        stand_path(&self.data_dir, &self.url)
    }

    /// Neue Temp-Datei neben der Cache-Kopie.
    fn temp(&self) -> PathBuf {
        self.data_dir.join("cache").join(format!("{}.tmp", uuid::Uuid::new_v4()))
    }

    /// Ein Server, der einen älteren oder anderen Stand liefert als zuletzt gesehen, könnte so
    /// etwa ein altes Kennwort zurückspielen. Fehlt der zuletzt gesehene Protokolleintrag in
    /// `file`, wird abgelehnt.
    fn check_rollback(&self, file: &DbFile) -> Result<(), Fault> {
        let Some(s) = read_stand(&self.stand()) else { return Ok(()) };
        if file.audit_has(s.seq, &s.hash) {
            return Ok(());
        }
        Err(tf(
            "Achtung: {} liefert einen älteren oder anderen Stand der Datenbank als zuletzt (Protokolleintrag Nr. {} fehlt). \
             Das kann ein Angriff sein, der Stand wird nicht übernommen.\n\
             Hat ein Administrator bewusst eine ältere Fassung am Server eingespielt, die Datei {} löschen.",
            "Warning: {} delivers an older or different state of the database than last time (audit entry no. {} is missing). \
             This can be an attack, the state is not taken over.\n\
             If an administrator deliberately restored an older version on the server, delete the file {}.",
            &[&self.url, &s.seq.to_string(), &self.stand().display().to_string()],
        ).into())
    }

    /// Prüft eine geholte Datei: öffnet mit dem Kontoschlüssel (Konto da und aktiv, Prüfwert),
    /// Rückspiel-Schutz.
    fn verify(&self, tmp: &Path) -> Result<DbFile, Fault> {
        let f = DbFile::open_with_kek(tmp, &self.user, &self.kek())?;
        self.check_rollback(&f).map_err(|f| f.fatal(true))?;
        Ok(f)
    }

    /// Vergisst die Revision im Rückspiel-Stand, der Protokolleintrag bleibt (Rückspiel-Schutz).
    /// Die nächste Abfrage holt dann den Stand vom Server, auch nach einem Neustart ohne Server.
    /// Ohne lesbaren Stand gibt es nichts zu vergessen (die Revision gilt dann ohnehin als leer).
    fn forget_revision(&self) -> Result<(), Fault> {
        let p = self.stand();
        let Some(mut v) = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return Ok(()) };
        v["revision"] = serde_json::Value::String(String::new());
        let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
        let written = std::fs::write(&tmp, serde_json::to_vec_pretty(&v).unwrap_or_default()).and_then(|_| std::fs::rename(&tmp, &p));
        written.map_err(|err| {
            let _ = std::fs::remove_file(&tmp);
            format!("{} {}: {err}", t("Datei nicht schreibbar:", "File not writable:"), p.display()).into()
        })
    }

    /// Merkt den neuesten Protokolleintrag von `file` und die Revision `rev` dazu.
    fn remember(&self, file: &DbFile, rev: &str) {
        let Some((seq, hash)) = file.audit_head() else { return };
        let p = self.stand();
        let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
        let body = serde_json::json!({ "url": self.url, "db_id": file.db_id(), "seq": seq, "hash": to_hex(&hash), "revision": rev });
        if std::fs::write(&tmp, serde_json::to_vec_pretty(&body).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    /// Holt die Datei in eine Temp-Datei und prüft sie: Kontoschlüssel passt, kein Rückspiel.
    /// Liefert Temp-Datei und Revision.
    fn fetch(&self, r: &mut HttpRemote) -> Result<(PathBuf, String), Fault> {
        let tmp = self.temp();
        let res = r.download(&tmp).and_then(|rev| {
            self.verify(&tmp)?;
            Ok(rev)
        });
        match res {
            Ok(rev) => Ok((tmp, rev)),
            Err(err) => {
                remove_temp(&tmp);
                Err(err)
            }
        }
    }
}

fn busy_text(holder: &str) -> String {
    tf(
        "Die Datenbank wird gerade von {} gespeichert. Bitte gleich nochmal versuchen.",
        "The database is being saved by {} right now. Please try again shortly.",
        &[holder],
    )
}

/// Holt die Sperre, wartet dafür bis zu `LOCK_WAIT_SECS`.
pub(super) fn acquire(r: &mut HttpRemote) -> Result<(), Fault> {
    let start = Instant::now();
    loop {
        match r.try_lock()? {
            None => return Ok(()),
            Some(holder) => {
                if start.elapsed() > Duration::from_secs(LOCK_WAIT_SECS) {
                    return Err(busy_text(&holder).into());
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

/// Ergebnis von `RemoteStore::open`; dazu der Kontoschlüssel zum Merken auf diesem PC.
pub enum Opened {
    Online(RemoteStore, SecretKey),
    /// Server nicht erreichbar, Cache-Kopie nur lesend
    Offline(RemoteStore, SecretKey),
    Failed(Fault),
}

/// Was die Abfrage im Hintergrund ergab.
enum Outcome {
    /// Revision unverändert
    Same,
    /// Neuer Stand, geprüft, liegt in der Temp-Datei
    Fetched(PathBuf, String),
    /// Server nicht erreichbar; mit Grund fürs Logbuch, wenn das Zertifikat abgelehnt wurde
    Offline(Option<String>),
    /// Datenbank gibt es auf dem Server nicht (404)
    Gone,
    /// Vorübergehender Fehler, die nächste Abfrage versucht es wieder
    Transient(Fault),
    /// Stand nicht übernehmbar
    Lost(Fault),
}

impl From<Fault> for Outcome {
    fn from(f: Fault) -> Outcome {
        if f.kind.is_unreachable() {
            Outcome::Offline(f.kind.is_cert().then(|| cert_refusal_text(&f)))
        } else if f.fatal {
            Outcome::Lost(f)
        } else {
            Outcome::Transient(f)
        }
    }
}

/// Laufende Abfrage im Hintergrund; `since` ist die Revision beim Start.
struct Job {
    since: String,
    rx: mpsc::Receiver<Outcome>,
}

/// Abfrage im Hintergrund-Thread über ihre eigene Verbindung (angemeldet mit dem
/// Signierschlüssel, bei OTP mit dem Ticket): Revision vergleichen, einen neuen Stand holen und
/// prüfen.
#[allow(clippy::too_many_arguments)]
fn check(
    conn: &Mutex<Option<HttpRemote>>,
    target: ServerTarget,
    pinned: &str,
    me: &Account,
    signer: SigningKey,
    ticket: Option<String>,
    place: &Place,
    since: &str,
    hook: Option<Box<dyn FnOnce() + Send>>,
) -> Outcome {
    let mut guard = conn.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(h) = hook {
        h();
    }
    let r = guard.get_or_insert_with(|| HttpRemote::for_signer(target, pinned, &me.id, signer.clone(), ticket.clone()));
    // Signierschlüssel und Ticket beim Start der Abfrage: nach einem eigenen Kennwortwechsel oder
    // dem Einrichten von OTP meldet eine Neuanmeldung so mit den neuen an
    r.set_signer(signer);
    r.set_otp_ticket(ticket);
    let out = match r.revision() {
        Ok(rev) if rev == since => Outcome::Same,
        Ok(_) => match place.fetch(r) {
            Ok((tmp, rev)) => Outcome::Fetched(tmp, rev),
            Err(f) => f.into(),
        },
        Err(err) => {
            // 404 kann auch ein Reverse-Proxy schicken (Server dahinter startet neu, falsche
            // location): gelöscht nur, wenn der Server selbst sagt, dass es sie nicht gibt
            if err.kind == Kind::NotFound && r.exists() == Ok(false) {
                Outcome::Gone
            } else {
                err.into()
            }
        }
    };
    if matches!(out, Outcome::Offline(_)) {
        // Eine Verbindung aus der Zeit davor kann tot sein, ohne dass es jemand merkt (VPN weg)
        *guard = None;
    }
    out
}

/// Angefangene Änderung (`open_change`): Sperre gehalten, neuester Stand geholt.
struct OpenChange {
    /// Kopie des Stands davor, zum Verwerfen
    before: PathBuf,
    /// Revision am Server und Merkmal des Stands (`written_mark`), auf denen die Änderung aufbaut
    rev: String,
    mark: WrittenMark,
}

pub struct RemoteStore {
    inner: FileStore,
    target: ServerTarget,
    pinned: String,
    place: Place,
    /// Verbindung zum Server für das Speichern im UI-Thread; `None` nach einem Öffnen ohne
    /// Server, bis zum ersten Speichern danach (meldet dann mit dem Signierschlüssel an).
    remote: RefCell<Option<HttpRemote>>,
    /// Eigene Verbindung der Abfrage im Hintergrund, damit sie das Speichern nie aufhält
    poll_conn: Arc<Mutex<Option<HttpRemote>>>,
    /// Revision am Server, der die Cache-Kopie entspricht: Ausgangsfassung jedes Uploads
    revision: RefCell<String>,
    /// Öffentlicher OTP-Schlüssel des Servers, `None` bis bekannt (nach einem Öffnen ohne Server)
    otp_key: RefCell<Option<Vec<u8>>>,
    /// OTP-Ticket für Neuanmeldungen: von der Anmeldung (neu oder mitgegeben)
    otp_ticket: RefCell<Option<String>>,
    /// Schlüsselstand vor einem eigenen Schlüsselwechsel (`rekey`), solange er läuft: wird die
    /// Änderung verworfen, kommt er gleich nach dem Zurückspielen zurück, vor dem Holen des
    /// neuesten Stands
    key_snap: RefCell<Option<crate::dbfile::file::KeySnap>>,
    /// Nur lesend, Server nicht erreichbar
    offline: Cell<bool>,
    /// Grund dafür, wenn das Zertifikat abgelehnt wurde (`RemoteOps::offline_reason`)
    offline_why: RefCell<Option<String>>,
    /// Beim Speichern offline gegangen, meldet das nächste `poll`
    went_offline: Cell<bool>,
    /// Die letzte Änderung (`mutate`) scheiterte beim oder nach dem Hochladen: ob der Server sie
    /// schon hat, ist offen (`RemoteOps::upload_tried`)
    upload_tried: Cell<bool>,
    /// Gemeinsamer Vorgang (`begin_group`): Verbindung mit gehaltener Sperre und der Stand davor.
    /// Solange er läuft, schreibt `mutate` nur in die Cache-Kopie
    group: RefCell<Option<(HttpRemote, OpenChange)>>,
    /// Datenbank am Server gelöscht (404), schon gemeldet; nur lesend bis sie wieder da ist
    gone: Cell<bool>,
    /// Speichern im Hintergrund (`bg.rs`)
    bg: bg::Slot,
    /// Ein fremder Stand ist übernommen, `catch_up_due` sieht nach, ob etwas nachzuholen ist
    catch_up: Cell<bool>,
    job: RefCell<Option<Job>>,
    last_poll: Cell<Instant>,
    /// Stand (`DbFile::rekey_state`), bei dem das Nachholen vorgemerkter Ordnerschlüssel zuletzt
    /// scheiterte: bis er sich ändert, kein neuer Versuch (sonst Sperre, Abgleich und Logbuch nach
    /// jedem fremden Upload)
    rekey_failed: RefCell<Option<Vec<u8>>>,
    /// Stand (`DbFile::escrow_state`), bei dem der Server das Nachholen des Hinterlegens zuletzt
    /// ablehnte: bis er sich ändert, kein neuer Versuch
    escrow_failed: RefCell<Option<Vec<u8>>>,
    /// Test-Haken zwischen Ändern und Hochladen
    #[cfg(test)]
    before_upload: RefCell<Option<Box<dyn FnOnce() + Send>>>,
    /// Test-Haken in der Abfrage, mit gehaltener Verbindung
    #[cfg(test)]
    in_poll: RefCell<Option<Box<dyn FnOnce() + Send>>>,
}

impl RemoteStore {
    /// Meldet an und öffnet. Online: Anmeldung (mit OTP-Code oder Ticket aus `otp`), Datei in
    /// eine Temp-Datei holen, prüfen (Kontoschlüssel, Rückspiel), dann als Cache-Kopie öffnen. Ist
    /// der Server nicht erreichbar und liegt eine Cache-Kopie vor, öffnet sie nur lesend, ohne
    /// OTP. `NeedOtp` und `BadOtp` öffnen nie die Cache-Kopie. Läuft im Hintergrund-Thread.
    pub fn open(t: ServerTarget, pinned: &str, user: &str, secret: Secret, otp: OtpInput, data_dir: &Path) -> Opened {
        let cache = cache_path(data_dir, &t.url());
        if let Some(dir) = cache.parent() {
            if let Err(err) = std::fs::create_dir_all(dir) {
                return Opened::Failed(format!("{}: {err}", dir.display()).into());
            }
        }
        match Self::open_online(&t, pinned, user, &secret, &otp, data_dir) {
            Ok((s, kek)) => Opened::Online(s, kek),
            Err(err) if err.kind.is_unreachable() && cache.is_file() => match Self::open_offline(&t, pinned, user, &secret, otp.ticket, data_dir) {
                Ok((s, kek)) => {
                    if err.kind.is_cert() {
                        let why = cert_refusal_text(&err);
                        s.inner.log("Warning", &format!("{why} ({})", t.url()), "Remoteject.Server.Open");
                        *s.offline_why.borrow_mut() = Some(why);
                    }
                    Opened::Offline(s, kek)
                }
                Err(err) => Opened::Failed(err),
            },
            Err(err) => Opened::Failed(err),
        }
    }

    fn open_online(target: &ServerTarget, pinned: &str, user: &str, secret: &Secret, otp: &OtpInput, data_dir: &Path) -> Result<(RemoteStore, SecretKey), Fault> {
        let (mut r, _, new_kek) = HttpRemote::connect(target.clone(), pinned, user, secret.clone(), otp)?;
        let kek = match secret {
            Secret::Kek(k) => k.clone(),
            Secret::Login(_) => new_kek.ok_or(Kind::BadLogin)?,
        };
        let place = Place::new(&target.url(), data_dir, user, &kek);
        let (tmp, rev) = place.fetch(&mut r)?;
        let cache = place.cache();
        if let Err(err) = std::fs::rename(&tmp, &cache) {
            remove_temp(&tmp);
            return Err(format!("{} {}: {err}", t("Datei nicht schreibbar:", "File not writable:"), cache.display()).into());
        }
        let file = DbFile::open_with_kek(&cache, user, &kek)?;
        // Der KEK kam aus Kennwort und Schlüsseldatei: diese gilt damit (Wiederherstellung des
        // persönlichen Bereichs)
        if let Secret::Login(login) = secret {
            file.remember_login_keyfile(login);
        }
        place.remember(&file, &rev);
        // Fehlt `otp_server` für diesen Server (nie verpackt, `remoteject-server --otp-reset`), hat der
        // Server keinen Code geprüft: dann prüft ihn die Anmeldung hier und verpackt danach neu
        let key = r.otp_key();
        let repack = file.otp_server_missing(key.as_deref().unwrap_or_default());
        if repack {
            file.verify_own_otp(&kek, &otp.code)?;
        }
        let ticket = r.otp_ticket();
        let store = Self::assemble(file, target, pinned, place, Some(r), rev, false, key.clone(), ticket)?;
        if let (true, Some(key)) = (repack, key) {
            store.repack_otp(&kek, &key, &otp.code);
        }
        // Die weiteren Ausnahmen von "Anmeldung schreibt nichts", jeweils nur bei Bedarf
        store.sign_own_box();
        store.catch_up_rekey();
        store.catch_up_escrow_once();
        Ok((store, kek))
    }

    /// Verpackt das eigene OTP-Geheimnis für den Server neu (nach der lokalen Prüfung des Codes)
    /// und meldet danach mit demselben Code noch einmal an, damit es ein Ticket gibt. Scheitert
    /// das, bleibt die Datenbank offen: die nächste Anmeldung versucht es wieder.
    fn repack_otp(&self, kek: &SecretKey, key: &[u8], code: &str) {
        if let Err(err) = self.mutate(|s| s.db().repack_own_otp(kek, key)) {
            self.inner.log("Error", &err, "Remoteject.Server.Otp");
            return;
        }
        if let Some(r) = self.remote.borrow_mut().as_mut() {
            match r.login_with_code(code) {
                Ok(()) => *self.otp_ticket.borrow_mut() = r.otp_ticket(),
                // Ohne Code und Ticket im Text; die Datenbank bleibt offen
                Err(err) => self.inner.log(
                    "Warning",
                    &format!("{} {err}", t("Anmeldung mit dem OTP-Code nach dem Neuverpacken gescheitert, die nächste Anmeldung fragt wieder nach dem Code:", "Sign-in with the OTP code after repacking failed, the next sign-in asks for the code again:")),
                    "Remoteject.Server.Otp",
                ),
            }
        }
    }

    fn open_offline(t: &ServerTarget, pinned: &str, user: &str, secret: &Secret, ticket: Option<String>, data_dir: &Path) -> Result<(RemoteStore, SecretKey), Fault> {
        let cache = cache_path(data_dir, &t.url());
        let (file, kek) = match secret {
            // Offline entfällt OTP, der Server kann den Code nicht prüfen
            Secret::Login(login) => DbFile::open_without_otp(&cache, user, login)?,
            Secret::Kek(k) => (DbFile::open_with_kek(&cache, user, k)?, k.clone()),
        };
        let place = Place::new(&t.url(), data_dir, user, &kek);
        place.check_rollback(&file)?;
        let rev = read_stand(&place.stand()).map(|s| s.revision).unwrap_or_default();
        Ok((Self::assemble(file, t, pinned, place, None, rev, true, None, ticket)?, kek))
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble(
        file: DbFile,
        t: &ServerTarget,
        pinned: &str,
        place: Place,
        remote: Option<HttpRemote>,
        rev: String,
        offline: bool,
        otp_key: Option<Vec<u8>>,
        otp_ticket: Option<String>,
    ) -> Result<RemoteStore, Fault> {
        let local = LocalState::open(&place.data_dir, &file.db_id())?;
        Ok(RemoteStore {
            inner: FileStore::new(file, local),
            target: t.clone(),
            pinned: pinned.to_string(),
            place,
            remote: RefCell::new(remote),
            poll_conn: Arc::new(Mutex::new(None)),
            revision: RefCell::new(rev),
            otp_key: RefCell::new(otp_key),
            otp_ticket: RefCell::new(otp_ticket.filter(|t| !t.is_empty())),
            key_snap: RefCell::new(None),
            offline: Cell::new(offline),
            offline_why: RefCell::new(None),
            went_offline: Cell::new(false),
            upload_tried: Cell::new(false),
            group: RefCell::new(None),
            gone: Cell::new(false),
            bg: bg::Slot::default(),
            catch_up: Cell::new(false),
            job: RefCell::new(None),
            last_poll: Cell::new(Instant::now()),
            rekey_failed: RefCell::new(None),
            escrow_failed: RefCell::new(None),
            #[cfg(test)]
            before_upload: RefCell::new(None),
            #[cfg(test)]
            in_poll: RefCell::new(None),
        })
    }

    /// Eine Frage an den Server im Hintergrund, zeichnet neu, sobald die Antwort da ist. Über die
    /// Verbindung der Abfrage: eine eigene meldete sich extra an und zählte als Anmeldung.
    fn ask<T: Send + 'static>(&self, ctx: &egui::Context, f: impl FnOnce(&mut HttpRemote) -> T + Send + 'static) -> mpsc::Receiver<T> {
        let (tx, rx) = mpsc::channel();
        let (conn, target, pinned) = (self.poll_conn.clone(), self.target.clone(), self.pinned.clone());
        let (me, signer, ticket) = (self.inner.db().me(), self.inner.db().signer(), self.otp_ticket.borrow().clone());
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new().name("rdpm-frage".into()).spawn(move || {
            let mut guard = conn.lock().unwrap_or_else(|p| p.into_inner());
            let _ = tx.send(f(guard.get_or_insert_with(|| HttpRemote::for_signer(target, &pinned, &me.id, signer, ticket))));
            drop(guard);
            ctx.request_repaint();
        });
        rx
    }

    fn go_offline(&self) {
        if !self.offline.replace(true) {
            self.went_offline.set(true);
        }
    }

    /// Übernimmt einen geholten Stand in die offene Cache-Kopie. Geprüft wird dabei noch einmal
    /// (seit dem Holen kann der gemerkte Stand weitergegangen sein), dazu dieselbe Datenbank.
    /// Ein Fehler beim Kopieren selbst ist vorübergehend.
    fn take_over(&self, tmp: &Path, rev: &str) -> Result<(), Fault> {
        let res = self.place.verify(tmp).and_then(|f| {
            if f.db_id() != self.inner.db().db_id() {
                return Err(Fault::from(t("Der Server liefert eine andere Datenbank als bisher.", "The server delivers a different database than before.")).fatal(true));
            }
            drop(f);
            self.inner.db().replace_from(tmp).map_err(|f| f.fatal(false))
        });
        remove_temp(tmp);
        res?;
        self.place.remember(self.inner.db(), rev);
        *self.revision.borrow_mut() = rev.to_string();
        Ok(())
    }

    /// Holt den neuesten Stand vom Server, falls sich dort etwas geändert hat.
    fn pull_if_changed(&self, r: &mut HttpRemote) -> Result<(), Fault> {
        if r.revision()? == *self.revision.borrow() {
            return Ok(());
        }
        let (tmp, rev) = self.place.fetch(r)?;
        Ok(self.take_over(&tmp, &rev)?)
    }

    /// Rahmen für jede Änderung: sperren, neuesten Stand holen, ändern, hochladen, entsperren.
    /// Scheitert etwas nach der Änderung, wird sie verworfen (Stand davor zurück) und, wenn der
    /// Server erreichbar ist, sein neuester Stand geholt. Wartet; läuft gerade ein Vorgang im
    /// Hintergrund, kommt der vorher zur Ruhe (`quiet`).
    fn mutate<T>(&self, f: impl FnOnce(&FileStore) -> Result<T, Fault>) -> Result<T, Fault> {
        if self.group.borrow().is_some() || self.bg.in_change() {
            return f(&self.inner);
        }
        if self.offline.get() {
            return Err(Kind::ReadOnly.into());
        }
        self.quiet();
        if self.offline.get() {
            return Err(Kind::ReadOnly.into());
        }
        let mut guard = self.remote.borrow_mut();
        let r = guard.get_or_insert_with(|| self.new_conn());
        let res = self.mutate_with(r, f);
        if self.offline.get() {
            // Eine Verbindung aus der Zeit davor kann tot sein, ohne dass es jemand merkt (VPN
            // weg): nach dem Wiederverbinden eine neue
            *guard = None;
        }
        res
    }

    /// Verbindung für die nächste Änderung behalten; ist der Server weg, braucht es dann eine neue.
    fn keep_conn(&self, r: HttpRemote) {
        *self.remote.borrow_mut() = (!self.offline.get()).then_some(r);
    }

    /// Verbindung zum Server für das Speichern, meldet sich mit dem Signierschlüssel an.
    fn new_conn(&self) -> HttpRemote {
        let db = self.inner.db();
        HttpRemote::for_signer(self.target.clone(), &self.pinned, &db.me().id, db.signer(), self.otp_ticket.borrow().clone())
    }

    /// `mutate` mit der Verbindung des UI-Threads.
    fn mutate_with<T>(&self, r: &mut HttpRemote, f: impl FnOnce(&FileStore) -> Result<T, Fault>) -> Result<T, Fault> {
        let open = self.open_change(r)?;
        let out = f(&self.inner);
        self.close_change(r, open, out)
    }

    /// Erster Teil einer Änderung: sperren, neuesten Stand holen, Stand davor sichern.
    fn open_change(&self, r: &mut HttpRemote) -> Result<OpenChange, Fault> {
        self.upload_tried.set(false);
        if let Err(err) = acquire(r) {
            return Err(self.net_failed(err));
        }
        let before = self.place.temp();
        let res = (|| {
            self.pull_if_changed(r)?;
            self.prepare_change(before.clone())
        })();
        res.map_err(|err: Fault| {
            if !err.kind.is_unreachable() {
                let _ = r.unlock();
            }
            remove_temp(&before);
            self.net_failed(err)
        })
    }

    /// Mit dem neuesten Stand: Kopie davor nach `before`, dann die Revision im Rückspiel-Stand
    /// vergessen. Stürzt das Programm mitten in der Änderung ab, holt der nächste Kontakt so sicher den
    /// Stand vom Server, sonst ginge die nie bestätigte Änderung mit dem nächsten Speichern hoch.
    fn prepare_change(&self, before: PathBuf) -> Result<OpenChange, Fault> {
        FileOps::vacuum_into(&self.inner, &before)?;
        let open = OpenChange { before, rev: self.revision.borrow().clone(), mark: self.written_mark()? };
        if let Err(w) = self.place.forget_revision() {
            self.inner.log("Error", &w, "Remoteject.Server.Save");
        }
        Ok(open)
    }

    /// Eine Änderung verwerfen: der Stand `before` zurück, dazu die Schlüssel davor, bevor ein
    /// neuerer Stand das Konto neu einliest. Ist der Server erreichbar, holt `newest` seinen neuesten
    /// Stand. Liefert die Meldung.
    fn undo_change(&self, before: &Path, base_rev: &str, err: Fault, newest: impl FnOnce() -> Result<(), Fault>) -> Fault {
        let offline = err.kind.is_unreachable();
        let restored = self.inner.db().replace_from(before);
        if let Some(snap) = self.key_snap.borrow_mut().take() {
            self.inner.db().restore_keys(snap);
        }
        if let Err(e) = restored {
            // Die Cache-Kopie hat jetzt einen unklaren Stand: nur lesend, und die gemerkte Revision
            // vergessen, damit der nächste Kontakt zum Server dessen Stand sicher neu holt
            *self.revision.borrow_mut() = String::new();
            if let Err(w) = self.place.forget_revision() {
                // Bis zum Neustart reicht die leere Revision im Speicher
                self.inner.log("Error", &w, "Remoteject.Server.Save");
            }
            let text = format!("{err}\n{e}");
            let both = err.with_text(text);
            if offline {
                return self.net_failed(both);
            }
            self.go_offline();
            return both;
        }
        self.place.remember(self.inner.db(), base_rev);
        if offline {
            return self.net_failed(err);
        }
        // Hat inzwischen ein anderer PC hochgeladen: dessen Stand holen
        match newest() {
            Err(e) if e.kind.is_unreachable() => self.go_offline(),
            _ => {}
        }
        if *self.revision.borrow() != base_rev { Kind::Changed.into() } else { err }
    }

    /// Zweiter Teil: das Ergebnis `out` der Änderung hochladen und entsperren, bei einem Fehler alles
    /// verwerfen.
    fn close_change<T>(&self, r: &mut HttpRemote, open: OpenChange, out: Result<T, Fault>) -> Result<T, Fault> {
        let OpenChange { before, rev: base_rev, mark } = open;
        // Das Hochladen hat begonnen: scheitert es jetzt, ist offen, ob der Server die Fassung hat
        let mut tried = false;
        let res: Result<T, Fault> = (|| {
            let out = out?;
            if self.written_mark()? == mark {
                // Nichts in die Datei geschrieben
                self.place.remember(self.inner.db(), &base_rev);
                return Ok(out);
            }
            #[cfg(test)]
            if let Some(hook) = self.before_upload.borrow_mut().take() {
                hook();
            }
            let up = self.place.temp();
            let rev = uuid::Uuid::new_v4().to_string();
            let base = self.revision.borrow().clone();
            let sent = FileOps::vacuum_into(&self.inner, &up).and_then(|_| {
                tried = true;
                r.upload(&up, &rev, &base)
            });
            remove_temp(&up);
            sent?;
            self.place.remember(self.inner.db(), &rev);
            *self.revision.borrow_mut() = rev;
            // Hat die Änderung den eigenen Signierschlüssel gewechselt (Kennwortwechsel), gilt die
            // Sitzung am Server nicht mehr: das Entsperren gleich danach meldet sich neu an und
            // braucht dafür schon den neuen Schlüssel, sonst bliebe die Sperre bis zum Ablauf liegen
            r.set_signer(self.inner.db().signer());
            Ok(out)
        })();
        let res = match res {
            Ok(out) => {
                let _ = r.unlock();
                Ok(out)
            }
            Err(err) => {
                self.upload_tried.set(tried);
                let offline = err.kind.is_unreachable();
                // Ohne Server läuft auch das Entsperren ins Zeitlimit; die Sperre läuft dort ab
                if !offline {
                    let _ = r.unlock();
                }
                match self.written_mark() {
                    // Lässt sich der Stand nicht lesen, sicherheitshalber zurückspielen
                    now if now.as_ref() != Ok(&mark) => Err(self.undo_change(&before, &base_rev, err, || self.pull_if_changed(r))),
                    _ => {
                        self.place.remember(self.inner.db(), &base_rev);
                        Err(self.net_failed(err))
                    }
                }
            }
        };
        remove_temp(&before);
        res
    }

    /// Woran `mutate_with` erkennt, ob `f` in die Datei geschrieben hat: Protokollkopf und
    /// Fingerabdruck von `user_prefs`, das ohne Protokolleintrag geändert wird.
    fn written_mark(&self) -> Result<WrittenMark, Fault> {
        let db = self.inner.db();
        Ok((db.audit_head(), db.prefs_digest()?))
    }

    /// Fehler einer Anfrage; war der Server nicht erreichbar, ab jetzt nur lesend.
    fn net_failed(&self, err: Fault) -> Fault {
        if err.kind.is_unreachable() {
            self.go_offline();
            if err.kind.is_cert() {
                let why = cert_refusal_text(&err);
                *self.offline_why.borrow_mut() = Some(why.clone());
                let text = format!("{}\n{why}", Fault::from(Kind::ReadOnly));
                return err.with_text(text);
            }
            let text = format!("{}\n{err}", Fault::from(Kind::ReadOnly));
            return err.with_text(text);
        }
        err
    }

    /// Startet die Abfrage im Hintergrund.
    fn start_job(&self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let since = self.revision.borrow().clone();
        let (conn, target, pinned, place) = (self.poll_conn.clone(), self.target.clone(), self.pinned.clone(), self.place.clone());
        let (me, signer, ticket) = (self.inner.db().me(), self.inner.db().signer(), self.otp_ticket.borrow().clone());
        let (ctx, since2) = (ctx.clone(), since.clone());
        #[cfg(test)]
        let hook = self.in_poll.borrow_mut().take();
        #[cfg(not(test))]
        let hook = None;
        let spawned = std::thread::Builder::new().name("rdpm-abgleich".into()).spawn(move || {
            let out = check(&conn, target, &pinned, &me, signer, ticket, &place, &since2, hook);
            // Ist der Store inzwischen geschlossen, bleibt keine Temp-Datei liegen
            if let Err(mpsc::SendError(Outcome::Fetched(tmp, _))) = tx.send(out) {
                remove_temp(&tmp);
            }
            ctx.request_repaint();
        });
        self.last_poll.set(Instant::now());
        if spawned.is_ok() {
            *self.job.borrow_mut() = Some(Job { since, rx });
        }
    }

    /// Übernimmt das Ergebnis einer Abfrage (im UI-Thread).
    fn finish(&self, since: &str, out: Outcome) -> Poll {
        let was_offline = self.offline.get();
        let reachable = || {
            self.gone.set(false);
            *self.offline_why.borrow_mut() = None;
            if self.offline.replace(false) {
                Poll::BackOnline
            } else {
                Poll::Nothing
            }
        };
        match out {
            Outcome::Same => reachable(),
            // Schon offline: nur der Grund kann sich ändern (VPN weg, dann ein anderer Host)
            Outcome::Offline(why) if was_offline => {
                if why.is_some() {
                    *self.offline_why.borrow_mut() = why;
                }
                Poll::Nothing
            }
            Outcome::Offline(why) => {
                if let Some(why) = &why {
                    self.inner.log("Warning", &format!("{why} ({})", self.target.url()), "Remoteject.Server.Poll");
                }
                *self.offline_why.borrow_mut() = why;
                self.offline.set(true);
                *self.remote.borrow_mut() = None;
                Poll::WentOffline
            }
            // Nur einmal melden, die weiteren Abfragen laufen still
            Outcome::Gone if self.gone.get() => Poll::Nothing,
            Outcome::Gone => {
                self.gone.set(true);
                self.offline.set(true);
                *self.remote.borrow_mut() = None;
                Poll::Gone
            }
            // Inzwischen selbst gespeichert (etwa das eigene Kennwort gewechselt): die Abfrage lief
            // mit dem alten Stand und den alten Schlüsseln, ihr Ergebnis ist überholt
            Outcome::Lost(_) if *self.revision.borrow() != since => Poll::Nothing,
            Outcome::Lost(err) => Poll::Lost(err),
            Outcome::Transient(err) => {
                // Im Logbuch, die nächste Abfrage versucht es wieder
                self.inner.log("Error", &err, "Remoteject.Server.Poll");
                Poll::Nothing
            }
            Outcome::Fetched(tmp, rev) => {
                if *self.revision.borrow() != since {
                    // Inzwischen selbst gespeichert: dieser Stand ist überholt, die nächste
                    // Abfrage holt den aktuellen
                    remove_temp(&tmp);
                    return reachable();
                }
                let taken = self.take_over(&tmp, &rev);
                // Das meldet gleich das Ergebnis, nicht noch einmal die nächste Abfrage
                let _ = self.inner.changed_elsewhere();
                if taken.is_ok() {
                    self.catch_up.set(true);
                }
                match taken {
                    Ok(()) if was_offline => reachable(),
                    Ok(()) => Poll::Changed,
                    Err(f) if f.fatal => Poll::Lost(f),
                    Err(f) => {
                        self.inner.log("Error", &f.text, "Remoteject.Server.Poll");
                        Poll::Nothing
                    }
                }
            }
        }
    }

    /// Nach einem übernommenen Stand: lässt sich ein nach einem Entzug vorgemerkter Ordnerschlüssel
    /// jetzt erneuern (etwa weil sich ein fehlendes Mitglied angemeldet hat), holt der Admin-Client
    /// das einmal nach. Geht es doch nicht, schreibt `retry_pending_rekey` nichts, also auch kein
    /// Upload. Fehler und die Gründe je Ordner, der noch wartet, landen im Logbuch.
    fn catch_up_rekey(&self) {
        if self.rekey_due() {
            self.rekey_done(self.mutate(|s| s.db().retry_pending_rekey()));
        }
    }

    fn rekey_due(&self) -> bool {
        // Schon bei diesem Stand gescheitert: erst wieder, wenn sich daran etwas ändert
        !self.offline.get() && self.inner.db().pending_rekey_ready() && self.rekey_failed.borrow().as_deref() != Some(self.inner.db().rekey_state().as_slice())
    }

    fn rekey_done(&self, r: Result<(usize, Vec<String>), Fault>) {
        let failed = match r {
            Ok((_, reasons)) => {
                self.inner.log_rekey(&reasons);
                !reasons.is_empty()
            }
            Err(err) => {
                self.inner.log("Error", &err, "Remoteject.Server.Rekey");
                // Sperre oder Netz gehen vorüber, eine Ablehnung des Servers nicht
                err.kind == Kind::Rejected
            }
        };
        *self.rekey_failed.borrow_mut() = failed.then(|| self.inner.db().rekey_state()).filter(|s| !s.is_empty());
    }

    /// Nach der Anmeldung und nach einem übernommenen Stand: fehlt die Hinterlegung des eigenen
    /// Bereichs für den Notfallschlüssel oder ist sie veraltet, einmal nachholen (eigener kurzer
    /// Schreibvorgang). Sonst keine Anfrage an den Server. Fehler nur ins Logbuch; lehnt der
    /// Server ab, bei unverändertem Stand kein neuer Versuch (wie `catch_up_rekey`).
    fn catch_up_escrow_once(&self) {
        if self.escrow_due() {
            let state = self.inner.db().escrow_state();
            self.escrow_done(state, self.mutate(|s| FileOps::catch_up_escrow(s)).map(|_| ()));
        }
    }

    fn escrow_due(&self) -> bool {
        !self.offline.get() && self.inner.db().escrow_pending() && self.escrow_failed.borrow().as_deref() != Some(self.inner.db().escrow_state().as_slice())
    }

    /// `state`: `DbFile::escrow_state` vor dem Versuch
    fn escrow_done(&self, state: Vec<u8>, r: Result<(), Fault>) {
        let failed = match r {
            Ok(()) => false,
            Err(err) => {
                self.inner.log("Error", &err, "Remoteject.Server.Escrow");
                // Sperre oder Netz gehen vorüber, eine Ablehnung des Servers nicht
                err.kind == Kind::Rejected
            }
        };
        *self.escrow_failed.borrow_mut() = failed.then_some(state);
    }

    /// Nach der Anmeldung: eigenen Box-Schlüssel signieren, falls die Datei keinen gültig
    /// signierten trägt (Konto aus einer älteren Fassung). Erst dann bekommt das Konto Ringe.
    /// Scheitert das, bleibt die Datenbank offen; die nächste Anmeldung versucht es wieder.
    fn sign_own_box(&self) {
        if self.inner.db().own_box_signed() {
            return;
        }
        if let Err(err) = self.mutate(|s| s.db().sign_own_box_key()) {
            self.inner.log("Error", &err, "Remoteject.Server.BoxKey");
        }
    }

    /// Eigener Schlüsselwechsel (Kennwort, Schlüsseldatei) über `mutate`. Erst nach gelungenem
    /// Upload bekommen `Place.kek` und die Verbindung (für die nächste Neuanmeldung) die neuen
    /// Schlüssel; scheitert er, gilt wieder der Schlüsselstand von vor dem Wechsel.
    fn rekey(&self, f: impl FnOnce(&FileStore) -> Result<SecretKey, Fault>) -> Result<SecretKey, Fault> {
        self.rekey_with(|s| f(s).map(|kek| (kek, ()))).map(|(kek, ())| kek)
    }

    /// Wie `rekey`, mit einem weiteren Ergebnis neben dem KEK (neuer Wiederherstellungscode).
    fn rekey_with<T>(&self, f: impl FnOnce(&FileStore) -> Result<(SecretKey, T), Fault>) -> Result<(SecretKey, T), Fault> {
        // Erst nach dem Holen des neuesten Stands, also im Rahmen von `mutate`; zurückgeholt wird er
        // dort gleich nach dem Zurückspielen
        let res = self.mutate(|s| {
            *self.key_snap.borrow_mut() = Some(s.db().key_snap());
            f(s)
        });
        // Nicht verbraucht: nichts zurückgespielt, also auch nichts nach dem Stand davor geholt
        let snap = self.key_snap.borrow_mut().take();
        match res {
            Ok((kek, more)) => {
                self.place.set_kek(kek.clone());
                if let Some(r) = self.remote.borrow_mut().as_mut() {
                    r.set_signer(self.inner.db().signer());
                }
                // Die Verbindung der Abfrage bekommt ihn mit der nächsten Abfrage (`check`)
                Ok((kek, more))
            }
            Err(err) => {
                if let Some(snap) = snap {
                    self.inner.db().restore_keys(snap);
                }
                Err(err)
            }
        }
    }

    /// OTP-Schlüssel des Servers: bekannt seit der Anmeldung oder jetzt erfragt.
    fn server_otp_key(&self) -> Result<Vec<u8>, Fault> {
        if let Some(k) = self.otp_key.borrow().clone() {
            return Ok(k);
        }
        if self.offline.get() {
            return Err(Kind::ReadOnly.into());
        }
        let key = HttpRemote::otp_key_of(&self.target, &self.pinned).map_err(|err| self.net_failed(err))?.ok_or_else(|| {
            t(
                "Der Server meldet keinen OTP-Schlüssel. Bitte den Remoteject-Server aktualisieren.",
                "The server does not report an OTP key. Please update the Remoteject server.",
            )
            .to_string()
        })?;
        *self.otp_key.borrow_mut() = Some(key.clone());
        Ok(key)
    }

    #[cfg(test)]
    fn set_before_upload(&self, f: impl FnOnce() + Send + 'static) {
        *self.before_upload.borrow_mut() = Some(Box::new(f));
    }

    #[cfg(test)]
    fn set_in_poll(&self, f: impl FnOnce() + Send + 'static) {
        *self.in_poll.borrow_mut() = Some(Box::new(f));
    }

    /// Läuft eine Abfrage im Hintergrund?
    #[cfg(test)]
    fn busy(&self) -> bool {
        self.job.borrow().is_some()
    }
}

impl RemoteOps for RemoteStore {
    fn offline(&self) -> bool {
        self.offline.get()
    }

    fn offline_reason(&self) -> Option<String> {
        self.offline.get().then(|| self.offline_why.borrow().clone()).flatten()
    }

    fn upload_tried(&self) -> bool {
        self.upload_tried.get()
    }

    #[cfg(test)]
    fn before_lock(&self, f: Box<dyn FnOnce() + Send>) {
        self.bg.set_before_lock(f);
    }

    #[cfg(test)]
    fn before_upload(&self, f: Box<dyn FnOnce() + Send>) {
        *self.before_upload.borrow_mut() = Some(f);
    }

    fn url(&self) -> String {
        self.place.url.clone()
    }

    fn otp_ticket(&self) -> Option<String> {
        self.otp_ticket.borrow().clone()
    }

    /// Meldet mit dem eben bestätigten Code neu an (wie `repack_otp`), das Ticket gilt danach für
    /// beide Verbindungen; die der Abfrage bekommt es mit der nächsten Abfrage (`check`).
    fn confirm_otp(&self, code: &str) -> Result<(), Fault> {
        if self.offline.get() {
            return Err(Kind::ReadOnly.into());
        }
        let mut guard = self.remote.borrow_mut();
        let r = guard.get_or_insert_with(|| {
            let db = self.inner.db();
            HttpRemote::for_signer(self.target.clone(), &self.pinned, &db.me().id, db.signer(), self.otp_ticket.borrow().clone())
        });
        match r.login_with_code(code) {
            Ok(()) => {
                *self.otp_ticket.borrow_mut() = r.otp_ticket();
                Ok(())
            }
            Err(err) => {
                let err = self.net_failed(err);
                if self.offline.get() {
                    // Wie bei `mutate`: nach dem Wiederverbinden eine neue Verbindung
                    *guard = None;
                }
                Err(err)
            }
        }
    }

    fn last_logins(&self, ctx: &egui::Context) -> mpsc::Receiver<Result<Option<LastLogins>, Fault>> {
        self.ask(ctx, |r| r.last_logins())
    }

    fn versions(&self, ctx: &egui::Context) -> mpsc::Receiver<Result<Option<Vec<OldVersion>>, Fault>> {
        self.ask(ctx, |r| r.versions())
    }

    fn fetch_version(&self, ctx: &egui::Context, id: &str, to: &Path) -> mpsc::Receiver<Result<(), Fault>> {
        let (id, to) = (id.to_string(), to.to_path_buf());
        self.ask(ctx, move |r| r.download_version(&id, &to))
    }

    fn client_files(&self) -> crate::update::ServerFiles {
        let (conn, target, pinned) = (self.poll_conn.clone(), self.target.clone(), self.pinned.clone());
        let (me, signer, ticket) = (self.inner.db().me(), self.inner.db().signer(), self.otp_ticket.borrow().clone());
        crate::update::ServerFiles::new(move |name| {
            let new = || HttpRemote::for_signer(target.clone(), &pinned, &me.id, signer.clone(), ticket.clone());
            // Die Dateien über eine eigene Verbindung, sonst steht die Abfrage so lange still
            let r = if name.is_empty() { conn.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(new).client_file(name) } else { new().patient().client_file(name) };
            r.map_err(String::from)
        })
    }

    fn bg_start(&self, ctx: &egui::Context) {
        self.start_bg(ctx)
    }

    fn bg_state(&self) -> BgState {
        self.state_bg()
    }

    fn bg_open(&self) -> Result<(), Fault> {
        self.open_bg()
    }

    fn bg_send(&self, commit: bool) -> Result<bool, Fault> {
        self.send_bg(commit)
    }

    fn bg_cancel(&self) {
        self.cancel_bg()
    }

    fn bg_drain(&self, max: Duration) -> Option<Result<(), Fault>> {
        self.drain_bg(max)
    }

    fn catch_up_due(&self) -> Vec<CatchUp> {
        if !self.catch_up.replace(false) {
            return Vec::new();
        }
        let mut v = Vec::new();
        if self.rekey_due() {
            v.push(CatchUp::Rekey);
        }
        if self.escrow_due() {
            v.push(CatchUp::Escrow(self.inner.db().escrow_state()));
        }
        v
    }

    fn catch_up(&self, which: &CatchUp) -> Result<Vec<String>, Fault> {
        match which {
            CatchUp::Rekey => self.mutate(|s| s.db().retry_pending_rekey()).map(|(_, reasons)| reasons),
            CatchUp::Escrow(_) => self.mutate(|s| FileOps::catch_up_escrow(s)).map(|_| Vec::new()),
        }
    }

    fn catch_up_done(&self, which: CatchUp, r: Result<Vec<String>, Fault>) {
        match which {
            CatchUp::Rekey => self.rekey_done(r.map(|reasons| (0, reasons))),
            CatchUp::Escrow(state) => self.escrow_done(state, r.map(|_| ())),
        }
    }

    fn poll(&self, ctx: &egui::Context, force: bool) -> Poll {
        if self.went_offline.replace(false) {
            return Poll::WentOffline;
        }
        // Während eines Vorgangs keine Abfrage, das Ergebnis einer laufenden bleibt bis danach liegen
        if self.bg.active() {
            return Poll::Nothing;
        }
        // Beim eigenen Speichern kam ein fremder Stand mit: die Oberfläche zeigt noch den alten
        if self.inner.changed_elsewhere() {
            return Poll::Changed;
        }
        let done = {
            let mut job = self.job.borrow_mut();
            match job.as_ref().map(|j| j.rx.try_recv()) {
                None => None,
                Some(Err(TryRecvError::Empty)) => return Poll::Nothing,
                Some(Err(TryRecvError::Disconnected)) => {
                    *job = None;
                    None
                }
                Some(Ok(out)) => job.take().map(|j| (j.since, out)),
            }
        };
        if let Some((since, out)) = done {
            return self.finish(&since, out);
        }
        if force || self.last_poll.get().elapsed() >= Duration::from_secs(POLL_SECS) {
            self.start_job(ctx);
        }
        Poll::Nothing
    }
}

impl Store for RemoteStore {
    fn location(&self) -> String {
        self.place.url.clone()
    }

    fn get_config_blob(&self, protocol: Protocol) -> Option<Vec<u8>> {
        self.inner.get_config_blob(protocol)
    }

    fn set_config_blob(&self, protocol: Protocol, blob: Vec<u8>) -> Result<(), Fault> {
        if self.inner.unchanged(Edit::Config(protocol, &blob)) {
            // Nur die Programmpfade dieses PCs
            return self.inner.set_config_blob(protocol, blob);
        }
        self.mutate(|s| s.set_config_blob(protocol, blob))
    }

    fn get_setting(&self, key: &str) -> Option<String> {
        self.inner.get_setting(key)
    }

    /// Nur der Name steht in der Datenbank (über den Server), alles andere ist lokal.
    fn set_setting(&self, key: &str, value: &str) {
        if !key.eq_ignore_ascii_case(NAME_KEY) {
            return self.inner.set_setting(key, value);
        }
        if let Err(err) = FileOps::rename(self, value) {
            self.inner.log("Error", &err, "Remoteject.Database.Rename");
        }
    }

    fn all_settings(&self) -> Vec<(String, String)> {
        self.inner.all_settings()
    }

    fn load_folders(&self) -> Vec<Folder> {
        self.inner.load_folders()
    }

    fn save_folder(&self, f: &Folder) -> Result<(), Fault> {
        if self.inner.unchanged(Edit::Folder(f)) {
            return self.inner.save_folder(f);
        }
        self.mutate(|s| s.save_folder(f))
    }

    fn set_folder_expanded(&self, id: &str, expanded: bool) {
        self.inner.set_folder_expanded(id, expanded)
    }

    fn local_flag(&self, id: &str) -> bool {
        self.inner.local_flag(id)
    }

    fn load_connections(&self) -> Vec<Connection> {
        self.inner.load_connections()
    }

    fn save_connection(&self, c: &Connection) -> Result<(), Fault> {
        if self.inner.unchanged(Edit::Connection(c)) {
            // Nur Nutzungsdaten, die liegen lokal
            return self.inner.save_connection(c);
        }
        self.mutate(|s| s.save_connection(c))
    }

    fn purge_deleted(&self) -> Result<usize, Fault> {
        self.mutate(|s| s.purge_deleted())
    }

    fn delete_connection_hard(&self, id: &str) -> Result<usize, Fault> {
        self.mutate(|s| s.delete_connection_hard(id))
    }

    fn load_credentials(&self) -> Vec<Credential> {
        self.inner.load_credentials()
    }

    fn save_credential(&self, c: &Credential) -> Result<(), Fault> {
        if self.inner.unchanged(Edit::Credential(c)) {
            return Ok(());
        }
        self.mutate(|s| s.save_credential(c))
    }

    fn delete_credential(&self, id: &str) -> Result<(), Fault> {
        self.mutate(|s| s.delete_credential(id))
    }

    fn load_settings(&self) -> Vec<SettingProfile> {
        self.inner.load_settings()
    }

    fn save_setting_profile(&self, p: &SettingProfile) -> Result<(), Fault> {
        if self.inner.unchanged(Edit::Profile(p)) {
            return Ok(());
        }
        self.mutate(|s| s.save_setting_profile(p))
    }

    fn delete_setting_profile(&self, id: &str) -> Result<(), Fault> {
        self.mutate(|s| s.delete_setting_profile(id))
    }

    fn load_apps(&self) -> Vec<ExtApp> {
        self.inner.load_apps()
    }

    fn save_app(&self, a: &ExtApp) -> Result<i64, Fault> {
        if self.inner.unchanged(Edit::App(a)) {
            return Ok(a.id);
        }
        self.mutate(|s| s.save_app(a))
    }

    fn delete_app(&self, id: i64) -> Result<(), Fault> {
        self.mutate(|s| s.delete_app(id))
    }

    fn load_keyseqs(&self) -> Vec<KeySequence> {
        self.inner.load_keyseqs()
    }

    fn save_keyseq(&self, k: &KeySequence) -> Result<(), Fault> {
        if self.inner.unchanged(Edit::KeySeq(k)) {
            return Ok(());
        }
        self.mutate(|s| s.save_keyseq(k))
    }

    fn delete_keyseq(&self, id: &str) -> Result<(), Fault> {
        self.mutate(|s| s.delete_keyseq(id))
    }

    fn load_icons(&self) -> Vec<IconRow> {
        self.inner.load_icons()
    }

    fn save_icon(&self, i: &IconRow) -> Result<(), Fault> {
        if self.inner.unchanged(Edit::Icon(i)) {
            return Ok(());
        }
        self.mutate(|s| s.save_icon(i))
    }

    fn delete_icon(&self, id: &str) -> Result<(), Fault> {
        self.mutate(|s| s.delete_icon(id))
    }

    fn log(&self, class: &str, message: &str, target: &str) {
        self.inner.log(class, message, target)
    }

    fn load_log(&self, from: &str, to: &str) -> Vec<LogEntry> {
        self.inner.load_log(from, to)
    }

    fn delete_log_range(&self, from: &str, to: &str) -> usize {
        self.inner.delete_log_range(from, to)
    }

    fn delete_log_all(&self) -> usize {
        self.inner.delete_log_all()
    }

    fn prune_log(&self, days: i64) {
        self.inner.prune_log(days)
    }

    fn enabled_plugins(&self) -> Vec<String> {
        self.inner.enabled_plugins()
    }

    fn set_enabled_plugins(&self, files: &[String]) {
        self.inner.set_enabled_plugins(files)
    }

    fn checkpoint(&self) {}

    /// Sperrt, holt den neuesten Stand und sammelt danach alles in der Cache-Kopie; `end_group` lädt
    /// es in einem Stück hoch.
    fn begin_group(&self) -> Result<(), Fault> {
        if self.offline.get() {
            return Err(Kind::ReadOnly.into());
        }
        if self.group.borrow().is_some() || self.bg.in_change() {
            return Err("begin_group: läuft schon".into());
        }
        self.quiet();
        if self.offline.get() {
            return Err(Kind::ReadOnly.into());
        }
        let mut r = self.remote.borrow_mut().take().unwrap_or_else(|| self.new_conn());
        let open = match self.open_change(&mut r) {
            Ok(open) => open,
            Err(e) => {
                self.keep_conn(r);
                return Err(e);
            }
        };
        if let Err(e) = self.inner.db().begin_group() {
            let res = self.close_change(&mut r, open, Err::<(), _>(e));
            self.keep_conn(r);
            return res;
        }
        *self.group.borrow_mut() = Some((r, open));
        Ok(())
    }

    /// Während eines Vorgangs im Hintergrund wirkungslos, dort entscheidet `bg_send`.
    fn end_group(&self, commit: bool) -> Result<(), Fault> {
        let Some((mut r, open)) = self.group.borrow_mut().take() else { return Ok(()) };
        let out = self.inner.db().end_group(commit);
        let res = self.close_change(&mut r, open, out);
        self.keep_conn(r);
        res
    }

    fn changed_elsewhere(&self) -> bool {
        self.inner.changed_elsewhere()
    }

    fn file(&self) -> Option<&dyn FileOps> {
        Some(self)
    }

    fn remote(&self) -> Option<&dyn RemoteOps> {
        Some(self)
    }
}

/// Lesen aus der Cache-Kopie; was die Datei ändert (Name, Konten, eigene Anmeldung), geht über
/// den Server (`mutate`).
impl FileOps for RemoteStore {
    fn me(&self) -> Account {
        self.inner.me()
    }

    fn role_downgraded(&self) -> bool {
        FileOps::role_downgraded(&self.inner)
    }

    fn check_password(&self, login: &Login) -> bool {
        self.inner.check_password(login)
    }

    fn verify_audit(&self) -> Result<usize, Fault> {
        self.inner.verify_audit()
    }

    fn audit_log(&self) -> Result<crate::dbfile::audit::AuditLog, Fault> {
        self.inner.audit_log()
    }

    fn db_id(&self) -> String {
        self.inner.db_id()
    }

    fn path(&self) -> &Path {
        FileOps::path(&self.inner)
    }

    fn vacuum_into(&self, target: &Path) -> Result<(), Fault> {
        FileOps::vacuum_into(&self.inner, target)
    }

    fn rename(&self, name: &str) -> Result<(), Fault> {
        if self.inner.get_setting(NAME_KEY).as_deref() == Some(name) {
            return Ok(());
        }
        self.mutate(|s| FileOps::rename(s, name))
    }

    fn db_settings(&self) -> std::collections::HashMap<String, String> {
        FileOps::db_settings(&self.inner)
    }

    fn set_db_settings(&self, changes: &[(&'static str, String)]) -> Result<(), Fault> {
        self.mutate(|s| FileOps::set_db_settings(s, changes))
    }

    fn users(&self) -> Vec<Account> {
        FileOps::users(&self.inner)
    }

    fn add_user(&self, username: &str, display: &str, role: Role, required: Required, start_pw: &str) -> Result<(), Fault> {
        self.mutate(|s| FileOps::add_user(s, username, display, role, required, start_pw))
    }

    fn update_user(&self, id: &str, display: &str, role: Role, state: AccountState, required: Required) -> Result<(), Fault> {
        // Ein Server bis 1.3.3 hielte das Konto für aktiv und ließe es weiter herein
        if state == AccountState::Paused && !self.offline.get() && !HttpRemote::can_pause(&self.target, &self.pinned).map_err(|err| self.net_failed(err))? {
            return Err(no_pause_text().into());
        }
        self.mutate(|s| FileOps::update_user(s, id, display, role, state, required))
    }

    fn update_user_from(&self, seen: &Account, display: &str, role: Role, state: AccountState, required: Required) -> Result<(), Fault> {
        if state == AccountState::Paused && !self.offline.get() && !HttpRemote::can_pause(&self.target, &self.pinned).map_err(|err| self.net_failed(err))? {
            return Err(no_pause_text().into());
        }
        // Verglichen wird mit dem Stand, den `mutate` gerade geholt hat
        self.mutate(|s| FileOps::update_user_from(s, seen, display, role, state, required))
    }

    fn reset_password(&self, id: &str, start_pw: &str) -> Result<(), Fault> {
        self.mutate(|s| FileOps::reset_password(s, id, start_pw))
    }

    fn reset_user_otp(&self, id: &str) -> Result<(), Fault> {
        self.mutate(|s| FileOps::reset_user_otp(s, id))
    }

    fn remove_user(&self, id: &str, discard_personal: bool) -> Result<String, Fault> {
        self.mutate(|s| FileOps::remove_user(s, id, discard_personal))
    }

    fn change_own_password(&self, old: &Login, new_password: &str) -> Result<SecretKey, Fault> {
        self.rekey(|s| FileOps::change_own_password(s, old, new_password))
    }

    fn set_own_keyfile(&self, current: &Login, keyfile: Option<Vec<u8>>) -> Result<(SecretKey, Option<String>), Fault> {
        self.rekey_with(|s| FileOps::set_own_keyfile(s, current, keyfile))
    }

    /// Verpackt das Geheimnis immer für den eigenen Server (`otp_key`), `server_pub` zählt nicht.
    fn set_own_otp(&self, current: &Login, secret: Option<&str>, _server_pub: Option<&[u8]>) -> Result<(), Fault> {
        let key = match secret {
            Some(_) => Some(self.server_otp_key()?),
            None => None,
        };
        self.mutate(|s| FileOps::set_own_otp(s, current, secret, key.as_deref()))?;
        // Ohne OTP gibt es kein Ticket mehr, auch nicht für die Verbindungen (die der Abfrage
        // bekommt es mit der nächsten Abfrage, `check`)
        if secret.is_none() {
            *self.otp_ticket.borrow_mut() = None;
            if let Some(r) = self.remote.borrow_mut().as_mut() {
                r.set_otp_ticket(None);
            }
        }
        Ok(())
    }

    fn can_edit_in(&self, folder_id: &str) -> bool {
        FileOps::can_edit_in(&self.inner, folder_id)
    }

    fn scope_of(&self, folder_id: &str) -> Option<String> {
        FileOps::scope_of(&self.inner, folder_id)
    }

    fn depth_of(&self, folder_id: &str) -> usize {
        FileOps::depth_of(&self.inner, folder_id)
    }

    fn folder_access(&self, folder_id: &str) -> Option<crate::dbfile::rings::FolderAccess> {
        FileOps::folder_access(&self.inner, folder_id)
    }

    fn set_folder_access(&self, folder_id: &str, restricted: bool, members: Vec<(String, bool)>) -> Result<(), Fault> {
        self.mutate(|s| FileOps::set_folder_access(s, folder_id, restricted, members))
    }

    fn set_folder_access_from(&self, seen: &Option<crate::dbfile::rings::FolderAccess>, folder_id: &str, restricted: bool, members: Vec<(String, bool)>) -> Result<(), Fault> {
        self.mutate(|s| FileOps::set_folder_access_from(s, seen, folder_id, restricted, members))
    }

    fn protect_preview(&self, folder_id: &str) -> crate::dbfile::rings::ProtectPreview {
        FileOps::protect_preview(&self.inner, folder_id)
    }

    fn revoke_users(&self, ids: &[String]) -> Result<(), Fault> {
        self.mutate(|s| FileOps::revoke_users(s, ids))
    }

    fn retry_pending_rekey(&self) -> Result<(usize, Vec<String>), Fault> {
        self.mutate(|s| FileOps::retry_pending_rekey(s))
    }

    fn rotate_db_key(&self) -> Result<crate::dbfile::dbkey::DbKeyReport, Fault> {
        self.mutate(|s| FileOps::rotate_db_key(s))
    }

    fn holds_db_key(&self, id: &str) -> bool {
        FileOps::holds_db_key(&self.inner, id)
    }

    fn pending_rekey(&self) -> usize {
        FileOps::pending_rekey(&self.inner)
    }

    fn pending_rekey_ready(&self) -> bool {
        FileOps::pending_rekey_ready(&self.inner)
    }

    fn move_folder(&self, id: &str, new_parent: &str, sort: i64) -> Result<Vec<String>, Fault> {
        self.mutate(|s| FileOps::move_folder(s, id, new_parent, sort))
    }

    fn move_connection(&self, id: &str, new_folder: &str, sort: i64) -> Result<Vec<String>, Fault> {
        self.mutate(|s| FileOps::move_connection(s, id, new_folder, sort))
    }

    fn check_delete_folder(&self, id: &str) -> Result<(), Fault> {
        FileOps::check_delete_folder(&self.inner, id)
    }

    fn own_key(&self) -> bool {
        FileOps::own_key(&self.inner)
    }

    fn personal_area(&self) -> Option<String> {
        FileOps::personal_area(&self.inner)
    }

    fn personal_state(&self) -> crate::dbfile::personal::PersonalState {
        FileOps::personal_state(&self.inner)
    }

    fn in_personal(&self, folder_id: &str) -> bool {
        FileOps::in_personal(&self.inner, folder_id)
    }

    fn owner_of(&self, folder_id: &str) -> Option<String> {
        FileOps::owner_of(&self.inner, folder_id)
    }

    fn create_personal_area(&self) -> Result<String, Fault> {
        self.mutate(|s| FileOps::create_personal_area(s))
    }

    fn needs_keyfile_confirm(&self) -> bool {
        FileOps::needs_keyfile_confirm(&self.inner)
    }

    /// Ändert nur den Stand im Speicher, deshalb ohne Sperre und Upload.
    fn confirm_own_keyfile(&self, login: &Login) -> Result<(), Fault> {
        FileOps::confirm_own_keyfile(&self.inner, login)
    }

    fn restore_personal_area(&self, keyfile: &[u8]) -> Result<Option<String>, Fault> {
        self.mutate(|s| FileOps::restore_personal_area(s, keyfile))
    }

    fn restore_personal_area_with_code(&self, code: &str) -> Result<Option<String>, Fault> {
        self.mutate(|s| FileOps::restore_personal_area_with_code(s, code))
    }

    fn new_recovery_code(&self) -> Result<String, Fault> {
        self.mutate(|s| FileOps::new_recovery_code(s))
    }

    fn discard_own_personal_area(&self) -> Result<(), Fault> {
        self.mutate(|s| FileOps::discard_own_personal_area(s))
    }

    fn escrow_info(&self) -> Option<crate::dbfile::escrow::EscrowInfo> {
        FileOps::escrow_info(&self.inner)
    }

    fn set_escrow(&self, new_file: &[u8], old_file: Option<&[u8]>) -> Result<(), Fault> {
        self.mutate(|s| FileOps::set_escrow(s, new_file, old_file))
    }

    fn confirm_escrow(&self, current_file: &[u8]) -> Result<(), Fault> {
        self.mutate(|s| FileOps::confirm_escrow(s, current_file))
    }

    fn catch_up_escrow(&self) -> Result<bool, Fault> {
        self.mutate(|s| FileOps::catch_up_escrow(s))
    }

    fn takeover_personal_area(&self, user_id: &str, escrow_file: &[u8]) -> Result<String, Fault> {
        self.mutate(|s| FileOps::takeover_personal_area(s, user_id, escrow_file))
    }

    fn escrow_waiting(&self) -> Vec<String> {
        FileOps::escrow_waiting(&self.inner)
    }

    fn superadmin_info(&self) -> Option<crate::dbfile::superadmin::SuperadminInfo> {
        FileOps::superadmin_info(&self.inner)
    }

    fn activate_superadmin(&self, escrow_file: &[u8], password: &str, keyfile_hash: &[u8]) -> Result<(), Fault> {
        self.mutate(|s| FileOps::activate_superadmin(s, escrow_file, password, keyfile_hash))
    }

    fn reset_superadmin(&self, escrow_file: &[u8], password: &str, keyfile_hash: &[u8]) -> Result<(), Fault> {
        self.mutate(|s| FileOps::reset_superadmin(s, escrow_file, password, keyfile_hash))
    }

    fn own_prefs(&self) -> crate::dbfile::prefs::Prefs {
        FileOps::own_prefs(&self.inner)
    }

    fn set_favorite(&self, conn_id: &str, on: bool) -> Result<(), Fault> {
        self.mutate(|s| FileOps::set_favorite(s, conn_id, on))
    }

    fn update_prefs(&self, change: &mut dyn FnMut(&mut crate::dbfile::prefs::Prefs) -> bool) -> Result<(), Fault> {
        self.mutate(|s| FileOps::update_prefs(s, &mut *change))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::dbfile::crypto::KdfParams;
    use crate::dbfile::file::{DbFile, Login};
    use crate::dbfile::local::LocalState;
    use crate::server::client::otp_expired_text;
    use crate::server::http::{set_test_limits, Limits};
    use crate::store::{Poll, RemoteOps, Store};
    use std::time::Duration;

    const INIT: &str = "einrichtung-test";
    const PW: &str = "pw-admin-1";

    /// Kurze Zeitlimits: der Server im selben Prozess lässt nach `stop` Verbindungen offen, eine
    /// Anfrage darüber hängt bis zum Zeitlimit (wie bei einem stummen Server).
    pub(super) fn short_limits() {
        let sec = Duration::from_secs;
        set_test_limits(Limits { connect: sec(1), api: sec(2), file: sec(3) });
    }

    pub(super) fn login(pw: &str) -> Login {
        Login { password: pw.into(), keyfile: None, ..Default::default() }
    }

    fn server_on(dir: &Path, listen: &str) -> remoteject_server::Handle {
        server_with(dir, listen, false)
    }

    /// Wie `server_on`, mit `tls` über HTTPS (eigenes, selbst signiertes Zertifikat).
    fn server_with(dir: &Path, listen: &str, tls: bool) -> remoteject_server::Handle {
        // Die Tests vergleichen seine deutschen Texte, die öffentliche Fassung beginnt mit Englisch
        remoteject_server::i18n::set_english(false);
        remoteject_server::start(remoteject_server::Config {
            data_dir: dir.join("srv"),
            listen: listen.into(),
            tls: if tls { remoteject_server::Tls::Auto } else { remoteject_server::Tls::Off },
            init_token: INIT.into(),
            keep_versions: 5,
            per_ip: remoteject_server::DEFAULT_PER_IP,
            hostname: "rdpm".into(),
            trusted_proxy: vec![],
            client_dir: Some(dir.join("client")),
        })
        .expect("Server starten")
    }

    /// Server im selben Prozess (HTTP) mit der Datenbank `team`, dazu die Datenordner zweier PCs
    /// A und B desselben Kontos. Räumt beim Verwerfen auf.
    pub(super) struct Env {
        pub(super) dir: PathBuf,
        pub(super) handle: Option<remoteject_server::Handle>,
        pub(super) port: u16,
        pub(super) target: ServerTarget,
        /// Gespeicherter Fingerabdruck beim Öffnen (nur mit TLS)
        pub(super) pinned: String,
        tls: bool,
        pub(super) a: PathBuf,
        pub(super) b: PathBuf,
    }

    impl Drop for Env {
        fn drop(&mut self) {
            if let Some(h) = self.handle.take() {
                h.stop();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Env {
        pub(super) fn new(name: &str) -> Env {
            Env::with_file(name, |_| {})
        }

        /// Wie `new`, `prep` ändert die neue Datei vor dem ersten Hochladen (etwa auf ein älteres Schema).
        fn with_file(name: &str, prep: impl FnOnce(&Path)) -> Env {
            Env::build(name, false, prep)
        }

        /// Wie `new`, der Server über HTTPS mit selbst signiertem Zertifikat, dessen Fingerabdruck
        /// beim Öffnen gespeichert ist (`pinned`).
        fn tls(name: &str) -> Env {
            Env::build(name, true, |_| {})
        }

        fn build(name: &str, tls: bool, prep: impl FnOnce(&Path)) -> Env {
            let dir = std::env::temp_dir().join("rdpm-remote-tests").join(format!("{name}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let handle = server_with(&dir, "127.0.0.1:0", tls);
            let port = handle.addr.port();
            let scheme = if tls { "https" } else { "http" };
            let target = ServerTarget::parse(&format!("{scheme}://127.0.0.1:{port}/db/team")).unwrap();
            let pinned = if tls { handle.fingerprint.clone().expect("Fingerabdruck") } else { String::new() };
            let p = dir.join("neu.rdpdb");
            drop(DbFile::create(&p, "Team", "admin", "Admin", &login(PW), KdfParams::minimum()).unwrap());
            prep(&p);
            HttpRemote::upload_new(&target, &pinned, INIT, &p, false).unwrap();
            let (a, b) = (dir.join("pc-a"), dir.join("pc-b"));
            Env { dir, handle: Some(handle), port, target, pinned, tls, a, b }
        }

        fn url(&self) -> String {
            self.target.url()
        }

        fn srv_file(&self) -> PathBuf {
            self.dir.join("srv").join("team.rdpdb")
        }

        pub(super) fn stop(&mut self) {
            self.handle.take().expect("Server läuft").stop();
        }

        pub(super) fn restart(&mut self) {
            self.handle = Some(server_with(&self.dir, &format!("127.0.0.1:{}", self.port), self.tls));
        }

        pub(super) fn open(&self, data: &Path, secret: Secret) -> Opened {
            self.open_as(data, "admin", secret, OtpInput::default())
        }

        fn open_as(&self, data: &Path, user: &str, secret: Secret, otp: OtpInput) -> Opened {
            RemoteStore::open(self.target.clone(), &self.pinned, user, secret, otp, data)
        }

        /// Wert einer Spalte von `users` in der Datei des Servers
        fn srv_user_blob(&self, user: &str, col: &str) -> Option<Vec<u8>> {
            rusqlite::Connection::open(self.srv_file())
                .unwrap()
                .query_row(&format!("SELECT {col} FROM users WHERE username = ?1"), [user], |r| r.get(0))
                .unwrap()
        }

        /// Protokolleinträge `action` in der Datei des Servers
        fn srv_audit_count(&self, action: &str) -> i64 {
            rusqlite::Connection::open(self.srv_file()).unwrap().query_row("SELECT COUNT(*) FROM audit WHERE action = ?1", [action], |r| r.get(0)).unwrap()
        }

        pub(super) fn online_kek(&self, data: &Path) -> (RemoteStore, SecretKey) {
            match self.open(data, Secret::Login(login(PW))) {
                Opened::Online(s, kek) => (s, kek),
                other => panic!("nicht online: {}", describe(&other)),
            }
        }

        pub(super) fn online(&self, data: &Path) -> RemoteStore {
            self.online_kek(data).0
        }

        /// Verbindungen am Server, gesehen von einem frischen dritten PC.
        pub(super) fn server_names(&self) -> Vec<String> {
            let c = self.dir.join(format!("pc-{}", uuid::Uuid::new_v4()));
            names(&self.online(&c))
        }
    }

    /// Leitung zum Testserver, die sich unterbrechen lässt: der Server hält dabei seine Sperren.
    pub(super) struct Line {
        pub(super) port: u16,
        cut: Arc<std::sync::atomic::AtomicBool>,
        open: Arc<Mutex<Vec<std::net::TcpStream>>>,
    }

    impl Line {
        pub(super) fn new(to: u16) -> Line {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let (cut, open) = (Arc::new(std::sync::atomic::AtomicBool::new(false)), Arc::new(Mutex::new(Vec::new())));
            let (c2, o2) = (cut.clone(), open.clone());
            std::thread::spawn(move || {
                for s in l.incoming().flatten() {
                    if c2.load(std::sync::atomic::Ordering::Relaxed) {
                        continue;
                    }
                    let Ok(t) = std::net::TcpStream::connect(("127.0.0.1", to)) else { continue };
                    for (mut from, mut into) in [(s.try_clone().unwrap(), t.try_clone().unwrap()), (t.try_clone().unwrap(), s.try_clone().unwrap())] {
                        std::thread::spawn(move || {
                            let _ = std::io::copy(&mut from, &mut into);
                            let _ = into.shutdown(std::net::Shutdown::Both);
                        });
                    }
                    o2.lock().unwrap().extend([s, t]);
                }
            });
            Line { port, cut, open }
        }

        pub(super) fn cut(&self, on: bool) {
            self.cut.store(on, std::sync::atomic::Ordering::Relaxed);
            if on {
                for s in self.open.lock().unwrap().drain(..) {
                    let _ = s.shutdown(std::net::Shutdown::Both);
                }
            }
        }
    }

    /// Im Cache-Ordner liegen nur Cache-Kopie und Rückspiel-Stand, keine Temp-Dateien.
    pub(super) fn assert_no_temp(data: &Path) {
        for f in std::fs::read_dir(data.join("cache")).unwrap().flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            assert!(name.ends_with(".rdpdb") || name.ends_with(".stand.json"), "{name}");
        }
    }

    fn describe(o: &Opened) -> String {
        match o {
            Opened::Online(..) => "Online".into(),
            Opened::Offline(..) => "Offline".into(),
            Opened::Failed(e) => format!("Failed: {e}"),
        }
    }

    pub(super) fn conn(name: &str) -> Connection {
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = name.into();
        c
    }

    pub(super) fn names(s: &dyn Store) -> Vec<String> {
        let mut v: Vec<String> = s.load_connections().into_iter().map(|c| c.name).collect();
        v.sort();
        v
    }

    /// Fragt sofort ab und wartet auf das Ergebnis.
    pub(super) fn poll_now(s: &RemoteStore) -> Poll {
        let ctx = egui::Context::default();
        let p = s.poll(&ctx, true);
        if p != Poll::Nothing {
            return p;
        }
        let t0 = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(20));
            let p = s.poll(&ctx, false);
            // Macht im Programm die Warteschlange (`App::pump_saves`)
            for w in s.catch_up_due() {
                let r = s.catch_up(&w);
                s.catch_up_done(w, r);
            }
            if p != Poll::Nothing || !s.busy() {
                return p;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "Abfrage hängt");
        }
    }

    /// Inhalt der Cache-Kopie, frisch geöffnet (etwa nach einem Neustart des Programms).
    fn cache_names(data: &Path, url: &str, kek: &SecretKey) -> Vec<String> {
        let f = DbFile::open_with_kek(&cache_path(data, url), "admin", kek).unwrap();
        names(&FileStore::new(f, LocalState::open_memory()))
    }

    #[test]
    fn paths_and_send() {
        let d = Path::new(r"C:\daten");
        let url = "https://srv:8444/db/team";
        let c = cache_path(d, url);
        let s = stand_path(d, url);
        assert_eq!(c.parent().unwrap(), d.join("cache"));
        let stem = c.file_stem().unwrap().to_string_lossy().to_string();
        assert_eq!(stem.len(), 16);
        assert!(stem.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!(c.extension().unwrap(), "rdpdb");
        assert_eq!(s, d.join("cache").join(format!("{stem}.stand.json")));
        assert_ne!(cache_path(d, "https://srv:8444/db/andere"), c);
        // Geöffnet wird im Hintergrund-Thread
        fn send<T: Send>() {}
        send::<RemoteStore>();
        send::<Opened>();
    }

    #[test]
    fn open_online_and_write() {
        let e = Env::new("online");
        let a = e.online(&e.a);
        let b = e.online(&e.b);
        assert!(!a.offline());
        assert_eq!((a.location(), a.url()), (e.url(), e.url()));
        assert_eq!(a.file().unwrap().path(), cache_path(&e.a, &e.url()));
        assert!(stand_path(&e.a, &e.url()).is_file());
        let f = Folder::new(ROOT_FOLDER, "Kunden");
        a.save_folder(&f).unwrap();
        let mut c = conn("DC01");
        c.parent = f.id.clone();
        a.save_connection(&c).unwrap();
        assert_eq!(names(&a), ["DC01"]);
        assert_eq!(poll_now(&b), Poll::Changed);
        assert!(b.load_folders().iter().any(|x| x.name == "Kunden"));
        assert_eq!(names(&b), ["DC01"]);
        assert_eq!(poll_now(&b), Poll::Nothing);
        // Nutzungsdaten und Aufklappzustand bleiben lokal: kein neuer Stand am Server
        c.con_time = 42;
        a.save_connection(&c).unwrap();
        a.set_folder_expanded(&f.id, true);
        assert_eq!(poll_now(&b), Poll::Nothing);
        assert_eq!(a.load_connections()[0].con_time, 42);
        assert_eq!(e.server_names(), ["DC01"]);
        assert_no_temp(&e.a);
        assert_no_temp(&e.b);
    }

    /// `remoteject-server --otp-reset` leert `otp_server` in der Datei des Servers. Ein PC mit älterer
    /// Cache-Kopie (darin noch das `otp_server` eines anderen Kontos) holt vor dem nächsten
    /// Speichern den neuen Stand; sonst lehnte der Server jeden Upload ab ("OTP-Daten eines
    /// Kontos setzt nur das Konto selbst.").
    #[test]
    fn otp_neu_is_pulled_before_next_upload() {
        use crate::dbfile::file::{Required, Role};
        short_limits();
        let mut e = Env::new("otpneu");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "zweiter", "Zweiter", Role::Editor, Required::default(), "start-kennwort-1").unwrap();
        // Das zweite Konto hat OTP für den Server eingerichtet (hier direkt in dessen Datei)
        e.stop();
        rusqlite::Connection::open(e.srv_file())
            .unwrap()
            .execute("UPDATE users SET otp_secret = x'01', otp_server = x'02' WHERE username = 'zweiter'", [])
            .unwrap();
        std::fs::write(e.dir.join("srv").join("team.rev"), "otp-zweiter").unwrap();
        e.restart();
        assert_eq!(poll_now(&a), Poll::Changed);
        // server-secret.bin neu: der Betreiber setzt die OTP-Prüfung bei angehaltenem Server zurück
        e.stop();
        assert_eq!(poll_now(&a), Poll::WentOffline);
        assert_eq!(remoteject_server::clear_server_otp(&e.srv_file(), &[]).unwrap(), 1);
        e.restart();
        assert_eq!(poll_now(&a), Poll::BackOnline);
        a.save_connection(&conn("Nach otp-neu")).unwrap();
        assert_eq!(e.server_names(), ["Nach otp-neu"]);
    }

    /// Review Focus 2: zwei PCs desselben Kontos, B speichert ohne vorher abzufragen. Jedes
    /// Speichern holt vorher den neuesten Stand, also geht nichts verloren.
    #[test]
    fn two_clients_no_lost_update() {
        let e = Env::new("zwei");
        let a = e.online(&e.a);
        let b = e.online(&e.b);
        a.save_connection(&conn("Eins")).unwrap();
        b.save_connection(&conn("Zwei")).unwrap();
        assert_eq!(names(&b), ["Eins", "Zwei"]);
        assert_eq!(e.server_names(), ["Eins", "Zwei"]);
        assert_eq!(poll_now(&a), Poll::Changed);
        assert_eq!(names(&a), ["Eins", "Zwei"]);
    }

    /// Review Focus 2: A lädt hoch, während B schon geholt hat. Der Server lehnt B ab, B holt den
    /// neuen Stand und meldet "zwischenzeitlich geändert"; B's Änderung ist verworfen.
    #[test]
    fn stale_base_is_refused_and_pulled() {
        let e = Env::new("veraltet");
        let a = e.online(&e.a);
        let b = e.online(&e.b);
        b.set_before_upload(move || a.save_connection(&conn("Von A")).unwrap());
        assert_eq!(b.save_connection(&conn("Von B")).unwrap_err(), Kind::Changed);
        assert_eq!(names(&b), ["Von A"]);
        assert!(!b.offline());
        assert_eq!(e.server_names(), ["Von A"]);
        // Danach geht es normal weiter
        b.save_connection(&conn("Von B")).unwrap();
        assert_eq!(e.server_names(), ["Von A", "Von B"]);
        assert_no_temp(&e.b);
    }

    /// Benutzerverwaltung: die eigene Anmeldung steht am Server; ohne Server kommt ein Fehler.
    #[test]
    fn last_logins_come_from_server() {
        short_limits();
        let mut e = Env::new("anmeldungen");
        let a = e.online(&e.a);
        let get = || a.last_logins(&egui::Context::default()).recv_timeout(Duration::from_secs(30)).unwrap();
        let l = get().unwrap().expect("Server kennt die Abfrage");
        let id = FileOps::me(&a).id;
        assert!((chrono::Utc::now().timestamp() - l[&id]).abs() < 60, "{l:?}");
        e.stop();
        assert!(get().is_err());
    }

    /// Review Focus 1: Server fällt nach dem Sperren weg. Die lokale Änderung ist verworfen, die
    /// Cache-Kopie hat den alten Stand, die Datenbank ist danach nur lesend.
    #[test]
    fn upload_failure_discards_local_change() {
        short_limits();
        let mut e = Env::new("hochladen");
        let (a, kek) = e.online_kek(&e.a);
        a.save_connection(&conn("Alt")).unwrap();
        let h = e.handle.take().unwrap();
        a.set_before_upload(move || h.stop());
        let t0 = Instant::now();
        let err = a.save_connection(&conn("Neu")).unwrap_err();
        assert!(t0.elapsed() < Duration::from_secs(12), "{:?}", t0.elapsed());
        assert!(err.kind == Kind::Offline, "{err}");
        assert_eq!(names(&a), ["Alt"]);
        assert!(a.offline());
        assert_eq!(poll_now(&a), Poll::WentOffline);
        assert_eq!(a.save_connection(&conn("Neu")).unwrap_err(), Kind::ReadOnly);
        drop(a);
        assert_eq!(cache_names(&e.a, &e.url(), &kek), ["Alt"]);
        assert_no_temp(&e.a);
    }

    /// Server, der die Verbindung annimmt und nie antwortet: Speichern scheitert innerhalb der
    /// Zeitlimits, ohne `forget_connections`.
    #[test]
    fn write_against_silent_server_fails_within_limits() {
        short_limits();
        let mut e = Env::new("stumm");
        let (a, kek) = e.online_kek(&e.a);
        a.save_connection(&conn("Alt")).unwrap();
        e.stop();
        let addr = format!("127.0.0.1:{}", e.port);
        let t0 = Instant::now();
        let l = loop {
            match std::net::TcpListener::bind(&addr) {
                Ok(l) => break l,
                Err(err) => {
                    assert!(t0.elapsed() < Duration::from_secs(5), "{err}");
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        };
        std::thread::spawn(move || {
            let mut held = vec![];
            for c in l.incoming().flatten() {
                held.push(c);
            }
        });
        let t0 = Instant::now();
        let err = a.save_connection(&conn("Neu")).unwrap_err();
        assert!(t0.elapsed() < Duration::from_secs(8), "{:?}", t0.elapsed());
        assert!(err.kind == Kind::Offline, "{err}");
        assert!(a.offline());
        drop(a);
        assert_eq!(cache_names(&e.a, &e.url(), &kek), ["Alt"]);
    }

    /// Review Focus 5: Server liefert einen älteren Stand. Abgelehnt, Cache-Kopie unverändert,
    /// auch beim nächsten Öffnen.
    #[test]
    fn rollback_is_refused_and_cache_kept() {
        let e = Env::new("rueckspiel");
        let a = e.online(&e.a);
        a.save_connection(&conn("Eins")).unwrap();
        let old = e.dir.join("alt.rdpdb");
        std::fs::copy(e.srv_file(), &old).unwrap();
        a.save_connection(&conn("Zwei")).unwrap();
        let cache = cache_path(&e.a, &e.url());
        let before = std::fs::read(&cache).unwrap();
        std::fs::copy(&old, e.srv_file()).unwrap();
        std::fs::write(e.dir.join("srv").join("team.rev"), "alt").unwrap();
        let stand = stand_path(&e.a, &e.url()).display().to_string();
        match poll_now(&a) {
            Poll::Lost(msg) => assert!(msg.contains(&stand), "{msg}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(std::fs::read(&cache).unwrap(), before);
        assert_eq!(names(&a), ["Eins", "Zwei"]);
        assert_no_temp(&e.a);
        drop(a);
        match e.open(&e.a, Secret::Login(login(PW))) {
            Opened::Failed(msg) => assert!(msg.contains(&stand), "{msg}"),
            other => panic!("{}", describe(&other)),
        }
        assert_eq!(std::fs::read(&cache).unwrap(), before);
    }

    #[test]
    fn offline_opens_read_only() {
        short_limits();
        let mut e = Env::new("offline");
        let (a, kek) = e.online_kek(&e.a);
        a.save_connection(&conn("Eins")).unwrap();
        drop(a);
        e.stop();
        let (s, kek2) = match e.open(&e.a, Secret::Login(login(PW))) {
            Opened::Offline(s, k) => (s, k),
            other => panic!("{}", describe(&other)),
        };
        assert_eq!(kek.0, kek2.0, "Kontoschlüssel zum Merken");
        assert!(s.offline());
        assert_eq!(names(&s), ["Eins"]);
        assert_eq!(s.save_connection(&conn("Neu")).unwrap_err(), Kind::ReadOnly);
        assert_eq!(s.file().unwrap().rename("Neu").unwrap_err(), Kind::ReadOnly);
        assert_eq!(names(&s), ["Eins"]);
        // Lokales geht weiter: Logbuch, Nutzungsdaten, Aufklappzustand, Optionen
        s.log("Info", "offline geschrieben", "Test");
        assert!(s.load_log("2000-01-01", "2100-01-01").iter().any(|l| l.message == "offline geschrieben"));
        let mut c = s.load_connections().remove(0);
        c.con_time = 7;
        s.save_connection(&c).unwrap();
        assert_eq!(s.load_connections()[0].con_time, 7);
        s.set_setting("Design", "Dunkel");
        assert_eq!(s.get_setting("Design").as_deref(), Some("Dunkel"));
        // Mit gemerktem Schlüssel genauso
        drop(s);
        assert!(matches!(e.open(&e.a, Secret::Kek(kek)), Opened::Offline(..)));
    }

    #[test]
    fn offline_without_cache_fails() {
        short_limits();
        let mut e = Env::new("ohne-cache");
        e.stop();
        match e.open(&e.a, Secret::Login(login(PW))) {
            Opened::Failed(err) => assert!(err.kind == Kind::Offline, "{err}"),
            other => panic!("{}", describe(&other)),
        }
        assert!(!cache_path(&e.a, &e.url()).exists());
    }

    /// Review Focus 4: offline geöffnet, der Server kommt zurück: ohne Neustart wieder schreibbar,
    /// mit dem Stand, den ein anderer PC inzwischen hochgeladen hat. Ebenso, wenn der Server
    /// während der Sitzung wegfällt.
    #[test]
    fn offline_then_online_again() {
        short_limits();
        let mut e = Env::new("zurueck");
        let a = e.online(&e.a);
        a.save_connection(&conn("Eins")).unwrap();
        drop(a);
        e.stop();
        let s = match e.open(&e.a, Secret::Login(login(PW))) {
            Opened::Offline(s, _) => s,
            other => panic!("{}", describe(&other)),
        };
        assert_eq!(poll_now(&s), Poll::Nothing, "noch offline");
        e.restart();
        e.online(&e.b).save_connection(&conn("Von B")).unwrap();
        assert_eq!(poll_now(&s), Poll::BackOnline);
        assert!(!s.offline());
        assert_eq!(names(&s), ["Eins", "Von B"]);
        s.save_connection(&conn("Zwei")).unwrap();
        assert_eq!(e.server_names(), ["Eins", "Von B", "Zwei"]);
        // Während der Sitzung weg und wieder da
        e.stop();
        assert_eq!(poll_now(&s), Poll::WentOffline);
        assert!(s.offline());
        assert_eq!(s.save_connection(&conn("Drei")).unwrap_err(), Kind::ReadOnly);
        e.restart();
        assert_eq!(poll_now(&s), Poll::BackOnline);
        s.save_connection(&conn("Drei")).unwrap();
        assert_eq!(e.server_names(), ["Drei", "Eins", "Von B", "Zwei"]);
    }

    /// Review Focus 4, häufigster Fall: Laptop startet ohne VPN, das VPN kommt, niemand hat etwas
    /// geändert. Danach muss Speichern gehen (Ausgangsfassung = Stand der Cache-Kopie).
    #[test]
    fn back_online_unchanged_can_save() {
        short_limits();
        let mut e = Env::new("zurueck-unveraendert");
        let a = e.online(&e.a);
        a.save_connection(&conn("Eins")).unwrap();
        drop(a);
        e.stop();
        let s = match e.open(&e.a, Secret::Login(login(PW))) {
            Opened::Offline(s, _) => s,
            other => panic!("{}", describe(&other)),
        };
        e.restart();
        assert_eq!(poll_now(&s), Poll::BackOnline);
        s.save_connection(&conn("Zwei")).unwrap();
        assert_eq!(e.server_names(), ["Eins", "Zwei"]);
    }

    /// Eine laufende Abfrage hält das Speichern im UI-Thread nicht auf: sie hat ihre eigene
    /// Verbindung.
    #[test]
    fn poll_does_not_block_save() {
        let e = Env::new("abfrage-parallel");
        let a = e.online(&e.a);
        let (tx, rx) = mpsc::channel::<()>();
        a.set_in_poll(move || {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        });
        let ctx = egui::Context::default();
        assert_eq!(a.poll(&ctx, true), Poll::Nothing);
        std::thread::sleep(Duration::from_millis(200));
        let t0 = Instant::now();
        a.save_connection(&conn("Eins")).unwrap();
        let took = t0.elapsed();
        let _ = tx.send(());
        assert!(took < Duration::from_secs(2), "Speichern wartete auf die Abfrage: {took:?}");
        // Das Ergebnis der Abfrage ist vom Speichern überholt und ändert nichts
        let t0 = Instant::now();
        while a.busy() && t0.elapsed() < Duration::from_secs(20) {
            let p = a.poll(&ctx, false);
            assert!(p == Poll::Nothing, "{p:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(names(&a), ["Eins"]);
    }

    /// Ein vorübergehender Fehler beim Abfragen (hier: der Server liefert eine kaputte Datei)
    /// schließt die Datenbank nicht: `Nothing`, Eintrag im Logbuch, beim nächsten Mal geht es
    /// weiter. Rückspiel bleibt `Lost` (`rollback_is_refused_and_cache_kept`).
    #[test]
    fn transient_poll_error_is_not_lost() {
        let e = Env::new("voruebergehend");
        let a = e.online(&e.a);
        let b = e.online(&e.b);
        let rev_path = e.dir.join("srv").join("team.rev");
        let (good, good_rev) = (std::fs::read(e.srv_file()).unwrap(), std::fs::read(&rev_path).unwrap());
        std::fs::write(e.srv_file(), "kaputt ".repeat(500)).unwrap();
        std::fs::write(&rev_path, "kaputt").unwrap();
        assert_eq!(poll_now(&b), Poll::Nothing);
        assert!(!b.offline());
        assert!(b.load_log("2000-01-01", "2100-01-01").iter().any(|l| l.class == "Error"), "im Logbuch");
        std::fs::write(e.srv_file(), good).unwrap();
        std::fs::write(&rev_path, good_rev).unwrap();
        a.save_connection(&conn("Eins")).unwrap();
        assert_eq!(poll_now(&b), Poll::Changed);
        assert_eq!(names(&b), ["Eins"]);
    }

    #[test]
    fn wrong_password_offline_refused() {
        short_limits();
        let mut e = Env::new("falsch-offline");
        drop(e.online(&e.a));
        e.stop();
        let cache = cache_path(&e.a, &e.url());
        let before = std::fs::read(&cache).unwrap();
        for secret in [Secret::Login(login("falsch")), Secret::Kek(SecretKey::random())] {
            match e.open(&e.a, secret) {
                Opened::Failed(err) => assert_eq!(err, Kind::BadLogin),
                other => panic!("{}", describe(&other)),
            }
        }
        assert_eq!(std::fs::read(&cache).unwrap(), before);
    }

    /// Vergisst die Verbindungen des Stores, wie nach einem echten Neustart des Servers
    /// (`HttpRemote::forget_connections`).
    fn forget(s: &RemoteStore) {
        *s.poll_conn.lock().unwrap() = None;
        *s.remote.borrow_mut() = None;
    }

    /// Benennt eine Datei am Server um, solange er angehalten ist (eine Antwort im Hintergrund
    /// kann die Datei noch kurz offen halten).
    fn rename_retry(from: &Path, to: &Path) {
        let t0 = Instant::now();
        while let Err(err) = std::fs::rename(from, to) {
            assert!(t0.elapsed() < Duration::from_secs(10), "{}: {err}", from.display());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn errors_logged(s: &RemoteStore) -> usize {
        s.load_log("2000-01-01", "2100-01-01").iter().filter(|l| l.class == "Error").count()
    }

    /// Datenbank am Server gelöscht: beim ersten 404 einmal `Gone` und nur lesend aus der
    /// Cache-Kopie, danach still, ohne Logeintrag je Abfrage. Ist sie wieder da, wie `BackOnline`.
    #[test]
    fn deleted_on_server_goes_read_only_once() {
        let mut e = Env::new("geloescht");
        let a = e.online(&e.a);
        a.save_connection(&conn("Eins")).unwrap();
        let parked = e.dir.join("geparkt.rdpdb");
        e.stop();
        rename_retry(&e.srv_file(), &parked);
        e.restart();
        forget(&a);
        assert_eq!(poll_now(&a), Poll::Gone);
        assert!(a.offline());
        assert_eq!(names(&a), ["Eins"], "Kopie bleibt offen");
        assert_eq!(a.save_connection(&conn("Zwei")).unwrap_err(), Kind::ReadOnly);
        assert_eq!(poll_now(&a), Poll::Nothing, "nur einmal gemeldet");
        assert_eq!(poll_now(&a), Poll::Nothing);
        assert_eq!(errors_logged(&a), 0, "kein Logeintrag je Abfrage");
        e.stop();
        rename_retry(&parked, &e.srv_file());
        e.restart();
        forget(&a);
        assert_eq!(poll_now(&a), Poll::BackOnline);
        assert!(!a.offline());
        a.save_connection(&conn("Zwei")).unwrap();
        assert_eq!(e.server_names(), ["Eins", "Zwei"]);
    }

    /// Löscht die Temp-Dateien im Cache-Ordner (darunter den Stand vor der Änderung), damit das
    /// Zurückspielen scheitert.
    fn drop_temps(cache: &Path) {
        for f in std::fs::read_dir(cache).unwrap().flatten() {
            if f.file_name().to_string_lossy().contains(".tmp") {
                std::fs::remove_file(f.path()).unwrap();
            }
        }
    }

    /// Text von `DbFile::replace_from`, wenn die Quelle fehlt
    const MISSING: &str = "Die Datei gibt es nicht.";

    /// Hochladen scheitert (Server weg) und das Zurückspielen auch: die Cache-Kopie hat einen
    /// unklaren Stand. Nur lesend, beide Fehler gemeldet, der gemerkte Stand verworfen, und ist
    /// der Server zurück, kommt sein Stand sicher neu, ohne die nicht hochgeladene Änderung.
    #[test]
    fn failed_restore_goes_read_only_offline() {
        short_limits();
        let mut e = Env::new("zurueckspielen-offline");
        let a = e.online(&e.a);
        a.save_connection(&conn("Alt")).unwrap();
        let h = e.handle.take().unwrap();
        let cache = e.a.join("cache");
        a.set_before_upload(move || {
            drop_temps(&cache);
            h.stop();
        });
        let err = a.save_connection(&conn("Neu")).unwrap_err();
        assert!(err.kind == Kind::Offline && err.contains(MISSING), "{err}");
        assert!(a.offline());
        assert_eq!(read_stand(&stand_path(&e.a, &e.url())).expect("Stand").revision, "", "gemerkte Revision verworfen");
        e.restart();
        assert_eq!(poll_now(&a), Poll::WentOffline);
        assert_eq!(poll_now(&a), Poll::BackOnline);
        assert_eq!(names(&a), ["Alt"], "Stand vom Server");
        a.save_connection(&conn("Zwei")).unwrap();
        assert_eq!(e.server_names(), ["Alt", "Zwei"]);
        assert_no_temp(&e.a);
    }

    /// Wie `failed_restore_goes_read_only_offline`, aber der Server ist da und lehnt ab (ein
    /// anderer PC hat dazwischen gespeichert): auch dann nur lesend, bis der Stand neu geholt ist.
    #[test]
    fn failed_restore_goes_read_only_online() {
        let e = Env::new("zurueckspielen-online");
        let a = e.online(&e.a);
        let b = e.online(&e.b);
        a.save_connection(&conn("Alt")).unwrap();
        let cache = e.a.join("cache");
        a.set_before_upload(move || {
            drop_temps(&cache);
            b.save_connection(&conn("Von B")).unwrap();
        });
        let err = a.save_connection(&conn("Neu")).unwrap_err();
        assert!(err.contains(MISSING) && err.kind != Kind::Offline && err.lines().count() >= 2, "{err}");
        assert!(a.offline());
        assert_eq!(read_stand(&stand_path(&e.a, &e.url())).expect("Stand").revision, "", "gemerkte Revision verworfen");
        assert_eq!(poll_now(&a), Poll::WentOffline);
        assert_eq!(poll_now(&a), Poll::BackOnline);
        assert_eq!(names(&a), ["Alt", "Von B"], "Stand vom Server");
        assert_no_temp(&e.a);
    }

    /// 404 von etwas anderem als dem Server (Reverse-Proxy, dessen Container neu startet, oder
    /// ohne VPN der Webserver des Hosters): kein `Gone` und kein Schließen, sondern nicht
    /// erreichbar, also nur lesend, bis der Server wieder antwortet.
    #[test]
    fn foreign_404_goes_offline_not_gone() {
        let e = Env::new("proxy-404");
        let mut a = e.online(&e.a);
        let own = a.target.clone();
        let proxy = super::super::client::tests::answering_with("404 Not Found", "<html><h1>Not Found</h1></html>");
        a.target = ServerTarget::parse(&proxy).unwrap();
        forget(&a);
        assert_eq!(poll_now(&a), Poll::WentOffline);
        assert!(a.offline() && !a.gone.get());
        assert_eq!(errors_logged(&a), 0, "kein HTML im Logbuch");
        a.target = own;
        forget(&a);
        assert_eq!(poll_now(&a), Poll::BackOnline);
        a.save_connection(&conn("Eins")).unwrap();
    }

    /// Ohne VPN meldet sich unter der Adresse ein anderer Server mit seinem Zertifikat. Bei einer
    /// geöffneten Datenbank heißt das: nicht erreichbar, nur lesend weiter (vorher: geschlossen,
    /// danach die Frage, ob man dem "neuen" Server traut). Der Grund steht im Logbuch.
    #[test]
    fn refused_certificate_goes_offline_not_closed() {
        let e = Env::tls("fremdes-zertifikat");
        let mut a = e.online(&e.a);
        a.save_connection(&conn("Eins")).unwrap();
        // Über eine CA vertraut, nichts gespeichert: das fremde Zertifikat ist "unbekannt"
        let fp = e.pinned.clone();
        a.pinned = String::new();
        forget(&a);
        assert_eq!(poll_now(&a), Poll::WentOffline);
        assert!(a.offline());
        assert_eq!(names(&a), ["Eins"], "Kopie bleibt offen");
        let log = a.load_log("2000-01-01", "2100-01-01");
        assert!(log.iter().any(|l| l.class == "Warning" && l.message.contains(&fp)), "Grund im Logbuch");
        assert!(a.offline_reason().is_some_and(|w| w.contains(&fp)), "Grund für die Statusleiste");
        assert_eq!(a.save_connection(&conn("Zwei")).unwrap_err(), Kind::ReadOnly);
        // Gespeicherter Fingerabdruck, ein anderes Zertifikat kommt: genauso
        a.pinned = format!("SHA256:{}", ["AB"; 32].join(":"));
        forget(&a);
        assert_eq!(poll_now(&a), Poll::Nothing, "schon offline");
        // VPN wieder da
        assert!(a.offline_reason().is_some_and(|w| w.contains("SHA256:AB:AB")), "Grund aktualisiert");
        a.pinned = fp;
        forget(&a);
        assert_eq!(poll_now(&a), Poll::BackOnline);
        assert_eq!(a.offline_reason(), None);
        a.save_connection(&conn("Zwei")).unwrap();
        // Beim Speichern bemerkt: nur lesend, mit lesbarem Grund
        let mut b = e.online(&e.b);
        b.pinned = String::new();
        forget(&b);
        let err = b.save_connection(&conn("Drei")).unwrap_err();
        assert!(err.kind.is_unreachable() && err.contains(&e.pinned), "{err}");
        assert!(b.offline());
        assert_eq!(e.server_names(), ["Eins", "Zwei"]);
    }

    /// Anmelden, während ein anderer Server antwortet: mit Cache-Kopie nur lesend aus ihr, ohne
    /// Frage nach dem Fingerabdruck. Ohne Cache-Kopie bleibt es bei der Frage (erstes Öffnen).
    #[test]
    fn refused_certificate_opens_cache_read_only() {
        let e = Env::tls("zertifikat-oeffnen");
        let (a, kek) = e.online_kek(&e.a);
        a.save_connection(&conn("Eins")).unwrap();
        drop(a);
        let changed = format!("SHA256:{}", ["AB"; 32].join(":"));
        for (pinned, secret) in [("", Secret::Kek(kek.clone())), (changed.as_str(), Secret::Login(login(PW)))] {
            match RemoteStore::open(e.target.clone(), pinned, "admin", secret, OtpInput::default(), &e.a) {
                Opened::Offline(s, _) => {
                    assert_eq!(names(&s), ["Eins"]);
                    assert!(s.offline_reason().is_some(), "Grund für die Statusleiste ({pinned})");
                    let log = s.load_log("2000-01-01", "2100-01-01");
                    assert!(log.iter().any(|l| l.class == "Warning" && l.message.contains(&e.pinned)), "Grund im Logbuch ({pinned})");
                }
                other => panic!("{pinned}: {}", describe(&other)),
            }
        }
        match RemoteStore::open(e.target.clone(), "", "admin", Secret::Login(login(PW)), OtpInput::default(), &e.b) {
            Opened::Failed(err) => assert_eq!(err, Kind::UnknownCert(e.pinned.clone())),
            other => panic!("{}", describe(&other)),
        }
    }

    const START: &str = "start-kennwort-1";
    const NEU: &str = "neues-kennwort-1";

    fn online(o: Opened) -> RemoteStore {
        match o {
            Opened::Online(s, _) => s,
            other => panic!("nicht online: {}", describe(&other)),
        }
    }

    fn failed(o: Opened) -> Fault {
        match o {
            Opened::Failed(err) => err,
            other => panic!("nicht gescheitert: {}", describe(&other)),
        }
    }

    /// Vergisst die offenen Verbindungen, behält aber Sitzung und Schlüssel der Verbindungen
    /// (nach einem Neustart des Servers melden sie sich damit neu an).
    fn forget_sockets(s: &RemoteStore) {
        if let Some(r) = s.remote.borrow_mut().as_mut() {
            r.forget_connections();
        }
        if let Some(r) = s.poll_conn.lock().unwrap().as_mut() {
            r.forget_connections();
        }
    }

    /// Nach dem Kennwortwechsel über den Server ist die Sperre gleich wieder frei. Der Upload macht
    /// die alte Sitzung ungültig, das Entsperren muss sich also schon mit dem neuen Signierschlüssel
    /// neu anmelden; mit dem alten scheiterte es still, und die Sperre blieb bis zum Ablauf liegen.
    #[test]
    fn password_change_releases_lock() {
        let e = Env::new("kennwort-sperre");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "ed", "Ed", Role::Editor, Required::default(), START).unwrap();
        let s = online(e.open_as(&e.b, "ed", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s, &login(START), NEU).unwrap();
        let held = a.remote.borrow_mut().as_mut().unwrap().try_lock().unwrap();
        assert_eq!(held, None, "Sperre des Kennwortwechsels liegt noch");
        let _ = a.remote.borrow_mut().as_mut().unwrap().unlock();
    }

    /// Ein Konto über den Server: Admin legt einen Leser an, der meldet sich mit dem Startkennwort
    /// an und ändert es. Danach gelten neuer Kontoschlüssel (Abfrage) und neuer Signierschlüssel
    /// (Neuanmeldung der Verbindungen), das alte Kennwort nicht mehr.
    #[test]
    fn server_account_flow() {
        short_limits();
        let mut e = Env::new("konten");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "leser", "Leser", Role::Reader, Required::default(), START).unwrap();
        assert!(FileOps::users(&a).iter().any(|u| u.username == "leser"));
        let l = online(e.open_as(&e.b, "leser", Secret::Login(login(START)), OtpInput::default()));
        assert!(l.me().must_change);
        let old_signer = l.inner.db().signer().verifying_key();
        let kek = FileOps::change_own_password(&l, &login(START), NEU).unwrap();
        assert!(!l.me().must_change);
        assert_eq!(l.place.kek().0, kek.0, "Place.kek ist der neue");
        assert_ne!(l.inner.db().signer().verifying_key(), old_signer);
        // Neuer Stand von A: die Abfrage prüft ihn mit dem neuen Kontoschlüssel
        a.save_connection(&conn("Eins")).unwrap();
        assert_eq!(poll_now(&l), Poll::Changed);
        assert_eq!(names(&l), ["Eins"]);
        // Nach einem Neustart des Servers melden sich beide Verbindungen mit dem neuen
        // Signierschlüssel neu an
        e.stop();
        e.restart();
        forget_sockets(&l);
        forget_sockets(&a);
        assert_eq!(poll_now(&l), Poll::Nothing);
        let kek2 = FileOps::change_own_password(&l, &login(NEU), "drittes-kennwort-1").unwrap();
        assert_eq!(l.place.kek().0, kek2.0);
        drop(l);
        let c = e.dir.join("pc-c");
        assert!(matches!(e.open_as(&c, "leser", Secret::Login(login("drittes-kennwort-1")), OtpInput::default()), Opened::Online(..)));
        for old in [START, NEU] {
            assert_eq!(failed(e.open_as(&c, "leser", Secret::Login(login(old)), OtpInput::default())), Kind::BadLogin);
        }
        // Der Admin verwaltet den Leser weiter über den Server
        let id = FileOps::users(&a).into_iter().find(|u| u.username == "leser").unwrap().id;
        FileOps::update_user(&a, &id, "Leser Zwei", Role::Reader, AccountState::Blocked, Required::default()).unwrap();
        assert!(FileOps::remove_user(&a, &id, false).is_ok());
        assert!(!FileOps::users(&a).iter().any(|u| u.username == "leser"));
    }

    /// Pausiert über den Server: die offene Sitzung endet, keine neue Anmeldung, nach dem
    /// Aktivieren geht alles mit dem alten Kennwort weiter.
    #[test]
    fn paused_account_over_the_server() {
        short_limits();
        let e = Env::new("konto-pause");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "ro", "Ro", Role::Reader, Required::default(), START).unwrap();
        let id = FileOps::users(&a).into_iter().find(|u| u.username == "ro").unwrap().id;
        let c = e.dir.join("pc-c");
        let open = || e.open_as(&c, "ro", Secret::Login(login(START)), OtpInput::default());
        let Opened::Online(ro, ..) = open() else { panic!("Anmeldung vor dem Pausieren") };
        FileOps::update_user(&a, &id, "Ro", Role::Reader, AccountState::Paused, Required::default()).unwrap();
        assert!(matches!(poll_now(&ro), Poll::Lost(m) if m.contains("pausiert")), "Sitzung endet");
        drop(ro);
        let err = failed(open());
        assert!(err.contains("pausiert"), "{err}");
        FileOps::update_user(&a, &id, "Ro", Role::Reader, AccountState::Active, Required::default()).unwrap();
        assert!(matches!(open(), Opened::Online(..)));
    }

    /// Kennwortwechsel, dessen Upload scheitert: Datei, Signierschlüssel und `Place.kek` bleiben
    /// die alten, am Server gilt weiter das alte Kennwort.
    #[test]
    fn failed_upload_keeps_old_password() {
        short_limits();
        let mut e = Env::new("kennwort-upload");
        let (a, kek) = e.online_kek(&e.a);
        let old_signer = a.inner.db().signer().verifying_key();
        let h = e.handle.take().unwrap();
        a.set_before_upload(move || h.stop());
        let err = FileOps::change_own_password(&a, &login(PW), NEU).err().expect("Upload scheitert");
        assert!(err.kind == Kind::Offline, "{err}");
        assert_eq!(a.inner.db().signer().verifying_key(), old_signer);
        assert_eq!(a.place.kek().0, kek.0);
        assert!(a.check_password(&login(PW)));
        assert!(!a.check_password(&login(NEU)));
        drop(a);
        e.restart();
        assert!(matches!(e.open(&e.b, Secret::Login(login(PW))), Opened::Online(..)));
        assert_eq!(failed(e.open(&e.b, Secret::Login(login(NEU)))), Kind::BadLogin);
    }

    /// Eine Abfrage, die vor dem eigenen Kennwortwechsel losgelaufen ist, kennt nur die alten
    /// Schlüssel und scheitert am neuen Stand. Ihr Ergebnis ist überholt und schließt die
    /// Datenbank nicht; die nächste Abfrage läuft mit den neuen Schlüsseln.
    #[test]
    fn poll_before_own_password_change_is_dropped() {
        let e = Env::new("abfrage-kennwort");
        let a = e.online(&e.a);
        let (tx, rx) = mpsc::channel::<()>();
        a.set_in_poll(move || {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        });
        let ctx = egui::Context::default();
        assert_eq!(a.poll(&ctx, true), Poll::Nothing);
        std::thread::sleep(Duration::from_millis(200));
        FileOps::change_own_password(&a, &login(PW), NEU).unwrap();
        let _ = tx.send(());
        let t0 = Instant::now();
        while a.busy() && t0.elapsed() < Duration::from_secs(20) {
            let p = a.poll(&ctx, false);
            assert!(p == Poll::Nothing, "{p:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        let b = online(e.open(&e.b, Secret::Login(login(NEU))));
        b.save_connection(&conn("Eins")).unwrap();
        assert_eq!(poll_now(&a), Poll::Changed);
        assert_eq!(names(&a), ["Eins"]);
    }

    /// Kennwortwechsel, dessen Upload scheitert, weil ein Administrator dazwischen das Konto
    /// geändert hat: alte Schlüssel zurück, das Konto aber so, wie es jetzt am Server steht.
    #[test]
    fn failed_rekey_keeps_pulled_account() {
        let e = Env::new("kennwort-dazwischen");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "leser", "Leser", Role::Reader, Required::default(), START).unwrap();
        let id = FileOps::users(&a).into_iter().find(|u| u.username == "leser").unwrap().id;
        let l = online(e.open_as(&e.b, "leser", Secret::Login(login(START)), OtpInput::default()));
        let old_signer = l.inner.db().signer().verifying_key();
        let id2 = id.clone();
        l.set_before_upload(move || {
            FileOps::update_user(&a, &id2, "Neuer Name", Role::Reader, AccountState::Active, Required::default()).unwrap();
        });
        let err = FileOps::change_own_password(&l, &login(START), NEU).err().expect("Upload scheitert");
        assert_eq!(err, Kind::Changed);
        assert_eq!(l.me().display_name, "Neuer Name", "Konto vom Server");
        assert!(l.me().must_change);
        assert_eq!(l.inner.db().signer().verifying_key(), old_signer);
        assert!(l.check_password(&login(START)));
    }

    /// Scheitert nach dem Neuverpacken die Anmeldung mit dem Code, steht das im Logbuch, ohne
    /// Code und ohne Ticket; die Datenbank bleibt offen.
    #[test]
    fn failed_login_after_repack_is_logged() {
        let e = Env::new("otp-verpacken-log");
        let a = e.online(&e.a);
        let secret = setup_otp(&a);
        drop(a);
        let (s, kek) = match e.open_as(&e.b, "admin", Secret::Login(login(PW)), with_code(code(&secret))) {
            Opened::Online(s, k) => (s, k),
            other => panic!("{}", describe(&other)),
        };
        let key = s.otp_key.borrow().clone().expect("OTP-Schlüssel des Servers");
        let wrong = wrong_code(&secret);
        s.repack_otp(&kek, &key, &wrong);
        let log: Vec<_> = s.load_log("2000-01-01", "2100-01-01").into_iter().filter(|l| l.target == "Remoteject.Server.Otp").collect();
        assert_eq!(log.len(), 1, "eine Zeile");
        assert!(!log[0].message.contains(&wrong), "{}", log[0].message);
        if let Some(t) = s.otp_ticket() {
            assert!(!log[0].message.contains(&t));
        }
        assert!(!s.offline());
    }

    /// Richtet OTP für `admin` über den Server ein; liefert das Geheimnis.
    fn setup_otp(a: &RemoteStore) -> String {
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "admin");
        FileOps::set_own_otp(a, &login(PW), Some(&secret), None).unwrap();
        secret
    }

    fn code(secret: &str) -> String {
        crate::otp::current_code(secret).unwrap()
    }

    /// Ein sicher falscher Code (eine Ziffer anders)
    fn wrong_code(secret: &str) -> String {
        let c = code(secret);
        let first = if c.starts_with('1') { '2' } else { '1' };
        format!("{first}{}", &c[1..])
    }

    fn with_code(c: String) -> OtpInput {
        OtpInput { code: c, ticket: None }
    }

    /// OTP über den Server: `otp_server` steht in der Datei, die Anmeldung verlangt den Code, danach
    /// reicht 7 Tage das Ticket.
    #[test]
    fn server_otp_with_ticket() {
        let e = Env::new("otp-ticket");
        let a = e.online(&e.a);
        let secret = setup_otp(&a);
        let blob = e.srv_user_blob("admin", "otp_server").expect("otp_server am Server");
        assert!(!a.inner.db().otp_server_missing(&blob[..32]));
        let pw = || Secret::Login(login(PW));
        let err = failed(e.open_as(&e.b, "admin", pw(), OtpInput::default()));
        assert_eq!(err, Kind::NeedOtp);
        assert!(err.kind != Kind::Offline);
        assert_eq!(failed(e.open_as(&e.b, "admin", pw(), with_code(wrong_code(&secret)))), Kind::BadOtp);
        let s = online(e.open_as(&e.b, "admin", pw(), with_code(code(&secret))));
        let ticket = s.otp_ticket().expect("Ticket nach der Anmeldung mit Code");
        drop(s);
        // Mit Ticket ohne Code, auch mit dem gemerkten Kontoschlüssel
        let s = online(e.open_as(&e.b, "admin", pw(), OtpInput { code: String::new(), ticket: Some(ticket.clone()) }));
        assert_eq!(s.otp_ticket().as_deref(), Some(ticket.as_str()), "das mitgegebene bleibt");
        drop(s);
        let kek = match e.open_as(&e.b, "admin", pw(), OtpInput { code: String::new(), ticket: Some(ticket.clone()) }) {
            Opened::Online(_, k) => k,
            other => panic!("{}", describe(&other)),
        };
        assert!(matches!(e.open_as(&e.b, "admin", Secret::Kek(kek.clone()), OtpInput { code: String::new(), ticket: Some(ticket) }), Opened::Online(..)));
        assert_eq!(failed(e.open_as(&e.b, "admin", Secret::Kek(kek), OtpInput::default())), Kind::NeedOtp);
    }

    /// Nach `remoteject-server --otp-reset` prüft der Server keinen Code mehr: die Anmeldung prüft ihn
    /// lokal und verpackt `otp_server` neu, danach prüft der Server wieder.
    #[test]
    fn otp_is_repacked_after_otp_neu() {
        short_limits();
        let mut e = Env::new("otp-nachziehen");
        let a = e.online(&e.a);
        let secret = setup_otp(&a);
        drop(a);
        e.stop();
        assert_eq!(remoteject_server::clear_server_otp(&e.srv_file(), &[]).unwrap(), 1);
        e.restart();
        assert!(e.srv_user_blob("admin", "otp_server").is_none());
        let pw = || Secret::Login(login(PW));
        assert_eq!(failed(e.open_as(&e.b, "admin", pw(), OtpInput::default())), Kind::NeedOtp, "lokal geprüft");
        assert_eq!(failed(e.open_as(&e.b, "admin", pw(), with_code(wrong_code(&secret)))), Kind::BadOtp);
        assert_eq!(e.srv_audit_count("OTP für den Server verpackt"), 0, "ohne Code nichts geschrieben");
        let s = online(e.open_as(&e.b, "admin", pw(), with_code(code(&secret))));
        assert!(!s.offline());
        assert_eq!(e.srv_audit_count("OTP für den Server verpackt"), 1);
        assert!(e.srv_user_blob("admin", "otp_server").is_some());
        let ticket = s.otp_ticket().expect("Ticket nach dem Neuverpacken");
        // Gemerkter Rückspiel-Stand ist der hochgeladene, Speichern geht weiter
        s.save_connection(&conn("Nach dem Verpacken")).unwrap();
        drop(s);
        // Der Server prüft wieder selbst: ohne Code und ohne Ticket nicht
        let c = e.dir.join("pc-c");
        assert_eq!(failed(e.open_as(&c, "admin", pw(), OtpInput::default())), Kind::NeedOtp);
        let s = online(e.open_as(&c, "admin", pw(), OtpInput { code: String::new(), ticket: Some(ticket) }));
        assert_eq!(names(&s), ["Nach dem Verpacken"]);
        assert_eq!(e.srv_audit_count("OTP für den Server verpackt"), 1, "nur einmal");
    }

    /// Ohne Server (Cache-Kopie, nur lesend) entfällt OTP.
    #[test]
    fn offline_open_needs_no_otp() {
        short_limits();
        let mut e = Env::new("otp-offline");
        let a = e.online(&e.a);
        let secret = setup_otp(&a);
        drop(a);
        drop(online(e.open_as(&e.b, "admin", Secret::Login(login(PW)), with_code(code(&secret)))));
        e.stop();
        let s = match e.open_as(&e.b, "admin", Secret::Login(login(PW)), OtpInput::default()) {
            Opened::Offline(s, _) => s,
            other => panic!("{}", describe(&other)),
        };
        assert!(s.offline());
    }

    /// OTP im laufenden Betrieb eingerichtet ("Anmeldung absichern"): mit dem bestätigten Code gibt
    /// es ein Ticket, auch die schon bestehende Verbindung der Abfrage meldet nach einem Neustart
    /// des Servers damit an (sonst "OTP-Bestätigung abgelaufen", ohne je bestätigt zu haben).
    #[test]
    fn otp_setup_gets_ticket_for_relogin() {
        let mut e = Env::new("otp-einrichten");
        let a = e.online(&e.a);
        assert_eq!(poll_now(&a), Poll::Nothing, "Verbindung der Abfrage steht");
        assert!(a.otp_ticket().is_none());
        let secret = setup_otp(&a);
        a.confirm_otp(&code(&secret)).unwrap();
        let ticket = a.otp_ticket().expect("Ticket nach dem Bestätigen");
        e.stop();
        e.restart();
        forget_sockets(&a);
        assert_eq!(poll_now(&a), Poll::Nothing, "Abfrage meldet mit dem Ticket neu an");
        a.save_connection(&conn("Nach dem Neustart")).unwrap();
        // Ein anderer PC kommt mit dem Ticket ohne Code an
        let s = online(e.open_as(&e.b, "admin", Secret::Login(login(PW)), OtpInput { code: String::new(), ticket: Some(ticket) }));
        assert_eq!(names(&s), ["Nach dem Neustart"]);
        drop(s);
        // OTP wieder entfernt: das Ticket ist auch im Speicher weg
        FileOps::set_own_otp(&a, &login(PW), None, None).unwrap();
        assert!(a.otp_ticket().is_none(), "Ticket nach dem Entfernen");
        assert!(a.remote.borrow().as_ref().is_some_and(|r| r.otp_ticket().is_none()));
    }

    /// Ticket abgelaufen: die Neuanmeldung der Abfrage scheitert an `OTP_NOETIG`, die Datenbank
    /// muss gesperrt und neu angemeldet werden.
    #[test]
    fn expired_ticket_is_lost() {
        let e = Env::new("otp-abgelaufen");
        let a = e.online(&e.a);
        let secret = setup_otp(&a);
        drop(a);
        let s = online(e.open_as(&e.b, "admin", Secret::Login(login(PW)), with_code(code(&secret))));
        *s.otp_ticket.borrow_mut() = Some("abgelaufen".into());
        match poll_now(&s) {
            Poll::Lost(msg) => assert_eq!(msg, otp_expired_text()),
            other => panic!("{other:?}"),
        }
        forget(&s);
        assert_eq!(s.save_connection(&conn("Neu")).unwrap_err(), otp_expired_text());
    }

    /// Entzug, während ein Mitglied noch keinen signierten Box-Schlüssel hat (Altkonto): die
    /// Freigabe ist am Server sofort weg, der neue Ordnerschlüssel bleibt vorgemerkt. Meldet sich
    /// das Mitglied an (und signiert dabei seinen Box-Schlüssel), holt der Admin-Client das beim
    /// nächsten Abgleich nach.
    #[test]
    fn pending_rekey_is_retried() {
        use crate::dbfile::file::{Required, Role};
        short_limits();
        let mut e = Env::new("rekey");
        let a = e.online(&e.a);
        for name in ["weg", "alt"] {
            FileOps::add_user(&a, name, name, Role::Editor, Required::default(), START).unwrap();
        }
        let id = |n: &str| FileOps::users(&a).into_iter().find(|u| u.username == n).unwrap().id;
        let (weg, alt) = (id("weg"), id("alt"));
        let f = Folder::new(ROOT_FOLDER, "A");
        a.save_folder(&f).unwrap();
        FileOps::set_folder_access(&a, &f.id, true, vec![(weg.clone(), true), (alt.clone(), true)]).unwrap();
        // Altkonto: Box-Schlüssel ohne Signatur, direkt in der Datei des Servers
        e.stop();
        rusqlite::Connection::open(e.srv_file()).unwrap().execute("UPDATE users SET box_sig = NULL WHERE username = 'alt'", []).unwrap();
        std::fs::write(e.dir.join("srv").join("team.rev"), "altkonto").unwrap();
        e.restart();
        forget_sockets(&a);
        assert_eq!(poll_now(&a), Poll::Changed);
        assert!(!FileOps::users(&a).into_iter().find(|u| u.id == alt).unwrap().box_ok);
        FileOps::update_user(&a, &weg, "weg", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        assert_eq!(FileOps::pending_rekey(&a), 1);
        assert!(!FileOps::pending_rekey_ready(&a));
        let srv_rows = |uid: &str| -> i64 {
            rusqlite::Connection::open(e.srv_file()).unwrap().query_row("SELECT COUNT(*) FROM group_access WHERE user_id = ?1", [uid], |r| r.get(0)).unwrap()
        };
        assert_eq!(srv_rows(&weg), 0, "am Server sofort draußen");
        let label = |s: &RemoteStore| s.inner.db().scope_key(&Some(f.id.clone())).unwrap().1;
        assert_eq!(label(&a), Some(format!("{}#0", f.id)));
        // Das Altkonto meldet sich an und signiert dabei seinen Box-Schlüssel
        let m = online(e.open_as(&e.b, "alt", Secret::Login(login(START)), OtpInput::default()));
        assert!(e.srv_user_blob("alt", "box_sig").is_some());
        drop(m);
        assert_eq!(poll_now(&a), Poll::Changed);
        assert_eq!(FileOps::pending_rekey(&a), 0);
        assert_eq!(label(&a), Some(format!("{}#1", f.id)));
        let pending: i64 = rusqlite::Connection::open(e.srv_file())
            .unwrap()
            .query_row("SELECT COUNT(*) FROM meta WHERE key = 'rekey_pending'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pending, 0);
        assert_eq!(srv_rows(&alt), 1);
        FileOps::verify_audit(&a).unwrap();
    }

    /// Scheitert das Nachholen eines vorgemerkten Ordnerschlüssels dauerhaft (hier eine beschädigte
    /// Zeile im Ordner), versucht es der Admin-Client nicht nach jedem fremden Upload wieder, erst
    /// wenn sich an Konten, Freigaben, Baum oder Liste etwas ändert.
    #[test]
    fn failed_rekey_is_not_retried_on_every_pull() {
        use crate::dbfile::file::{Required, Role};
        short_limits();
        let mut e = Env::new("rekey_fest");
        let a = e.online(&e.a);
        for name in ["weg", "ed"] {
            FileOps::add_user(&a, name, name, Role::Editor, Required::default(), START).unwrap();
        }
        let weg = FileOps::users(&a).into_iter().find(|u| u.username == "weg").unwrap().id;
        let f = Folder::new(ROOT_FOLDER, "A");
        a.save_folder(&f).unwrap();
        FileOps::set_folder_access(&a, &f.id, true, vec![(weg.clone(), true)]).unwrap();
        let mut c = conn("In A");
        c.parent = f.id.clone();
        a.save_connection(&c).unwrap();
        // Beschädigt, direkt in der Datei des Servers: das Neuversiegeln von A scheitert daran
        e.stop();
        rusqlite::Connection::open(e.srv_file()).unwrap().execute("UPDATE connections SET data = x'00' WHERE id = ?1", [&c.id]).unwrap();
        std::fs::write(e.dir.join("srv").join("team.rev"), "kaputt").unwrap();
        e.restart();
        forget_sockets(&a);
        assert_eq!(poll_now(&a), Poll::Changed);
        FileOps::update_user(&a, &weg, "weg", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        assert_eq!(FileOps::pending_rekey(&a), 1);
        assert!(FileOps::pending_rekey_ready(&a));
        let tries = || a.load_log("2000-01-01", "2100-01-01").iter().filter(|l| l.target.ends_with("Rekey")).count();
        let n0 = tries();
        // Fremde Uploads: der erste holt es einmal nach (scheitert), die weiteren nicht mehr
        let s_ed = online(e.open_as(&e.b, "ed", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s_ed, &login(START), NEU).unwrap();
        // Gibt auch die Sperre des Kennwortwechsels frei
        s_ed.save_connection(&conn("null")).unwrap();
        assert_eq!(poll_now(&a), Poll::Changed);
        assert_eq!(tries(), n0 + 1);
        for name in ["eins", "zwei"] {
            s_ed.save_connection(&conn(name)).unwrap();
            assert_eq!(poll_now(&a), Poll::Changed);
        }
        assert_eq!(tries(), n0 + 1, "erneut versucht, obwohl sich nichts geändert hat");
        // Ändert sich etwas, worauf es ankommt (ein Konto), wieder einmal
        FileOps::add_user(&a, "neu", "neu", Role::Editor, Required::default(), START).unwrap();
        s_ed.save_connection(&conn("drei")).unwrap();
        assert_eq!(poll_now(&a), Poll::Changed);
        assert_eq!(tries(), n0 + 2);
        assert_eq!(FileOps::pending_rekey(&a), 1);
    }

    /// Geschützte Ordner über den Server: Schützen, Pflichtwechsel der Mitglieder (eigene Freigabe
    /// an den neuen Box-Schlüssel), Ändern und Verschieben mit "darf ändern", Ordner in den
    /// geschützten Ordner verschieben und der Entzug (beide Stufen in einem Upload) gehen durch.
    /// Ein Bearbeiter, der in A nur lesen darf, kommt mit einer manipulierten Datei nicht durch.
    /// Entzug mit getrennten Stufen: `pending_rekey_is_retried`.
    #[test]
    fn protected_folders_through_server() {
        short_limits();
        let e = Env::new("geschuetzt");
        let a = e.online(&e.a);
        for name in ["ed", "ro"] {
            FileOps::add_user(&a, name, name, Role::Editor, Required::default(), START).unwrap();
        }
        let id = |n: &str| FileOps::users(&a).into_iter().find(|u| u.username == n).unwrap().id;
        let (ed, ro) = (id("ed"), id("ro"));
        let (fa, fm) = (Folder::new(ROOT_FOLDER, "A"), Folder::new(ROOT_FOLDER, "M"));
        a.save_folder(&fa).unwrap();
        a.save_folder(&fm).unwrap();
        let mut cm = conn("In M");
        cm.parent = fm.id.clone();
        a.save_connection(&cm).unwrap();
        FileOps::set_folder_access(&a, &fa.id, true, vec![(ed.clone(), true), (ro.clone(), false)]).unwrap();
        let label = |s: &RemoteStore| s.inner.db().scope_key(&Some(fa.id.clone())).unwrap().1;
        assert_eq!(label(&a), Some(format!("{}#0", fa.id)));

        let s_ed = online(e.open_as(&e.dir.join("pc-ed"), "ed", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s_ed, &login(START), NEU).unwrap();
        assert!(FileOps::can_edit_in(&s_ed, &fa.id), "Ring nach dem Pflichtwechsel");
        let mut ca = conn("In A");
        ca.parent = fa.id.clone();
        s_ed.save_connection(&ca).unwrap();
        FileOps::move_connection(&s_ed, &ca.id, ROOT_FOLDER, 0).unwrap();
        FileOps::move_connection(&s_ed, &ca.id, &fa.id, 0).unwrap();
        FileOps::move_folder(&s_ed, &fm.id, &fa.id, 0).unwrap();

        let s_ro = online(e.open_as(&e.dir.join("pc-ro"), "ro", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s_ro, &login(START), NEU).unwrap();
        assert!(!FileOps::can_edit_in(&s_ro, &fa.id));
        assert_eq!(names(&s_ro), ["In A", "In M"]);
        let forged = [
            (
                format!("INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('{}', '{}', x'00', 't', 'ro')", uuid::Uuid::new_v4(), fa.id),
                "geschützten Ordner",
            ),
            (format!("UPDATE group_access SET can_edit = 1 WHERE user_id = '{ro}'"), "Administrator"),
            (format!("UPDATE folders SET restricted = 0 WHERE id = '{}'", fa.id), "Administrator"),
        ];
        let before = std::fs::read(e.srv_file()).unwrap();
        for (sql, why) in forged {
            let err = s_ro
                .mutate(|s| {
                    s.db().write(|tx, ctx| {
                        tx.execute(&sql, []).map_err(|e| e.to_string())?;
                        ctx.audit(tx, "Test", "Ordner", &fa.id, "")
                    })
                })
                .expect_err(&format!("manipulierte Datei angenommen: {sql}"));
            assert!(err.kind == Kind::Rejected && err.contains(why), "{sql}: {err}");
        }
        assert_eq!(std::fs::read(e.srv_file()).unwrap(), before, "Server-Datei unverändert");
        assert_eq!(names(&s_ro), ["In A", "In M"], "lokale Änderung verworfen");

        // Entzug: Stufe 1 (Freigabe weg, vorgemerkt) und Stufe 2 (neuer Schlüssel) in einem Upload
        FileOps::update_user(&a, &ro, "ro", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        assert_eq!(FileOps::pending_rekey(&a), 0);
        assert_eq!(label(&a), Some(format!("{}#1", fa.id)));
        assert_eq!(poll_now(&s_ed), Poll::Changed);
        assert_eq!(label(&s_ed), Some(format!("{}#1", fa.id)));
        assert_eq!(names(&s_ed), ["In A", "In M"]);
        FileOps::verify_audit(&a).unwrap();
    }

    /// Persönlicher Bereich über den Server: ein Leser legt ihn nach dem eigenen Kennwortwechsel an
    /// und schreibt darin; ein Administrator kommt per veränderter Datei nicht hinein; nach einem
    /// Reset ändert der Leser am Bereich erst nach dem eigenen Wechsel etwas und stellt ihn dann mit
    /// der Schlüsseldatei wieder her; der Administrator entfernt das Konto mit Verwerfen. Eine Datei
    /// ohne die Spalten `recovery` und `recovery_code` rüstet das nächste Schreiben nach.
    #[test]
    fn personal_area_through_server() {
        use crate::dbfile::personal::PersonalState;
        short_limits();
        let e = Env::new("persoenlich");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "ro", "ro", Role::Reader, Required::default(), START).unwrap();
        let ro = FileOps::users(&a).into_iter().find(|u| u.username == "ro").unwrap().id;
        let admin = a.me().id;
        let hash = vec![7u8; 32];
        let srv_count = |sql: &str, arg: &str| -> i64 { rusqlite::Connection::open(e.srv_file()).unwrap().query_row(sql, [arg], |r| r.get(0)).unwrap() };

        let s = online(e.open_as(&e.dir.join("pc-ro"), "ro", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s, &login(START), NEU).unwrap();
        FileOps::set_own_keyfile(&s, &login(NEU), Some(hash.clone())).unwrap();
        FileOps::create_personal_area(&s).expect("Leser legt Bereich an");
        let area = FileOps::personal_area(&s).expect("Bereich offen");
        let mut c = conn("Privat");
        c.parent = area.clone();
        s.save_connection(&c).expect("Leser schreibt im eigenen Bereich");
        assert_eq!(names(&s), ["Privat"]);
        assert_eq!(srv_count("SELECT COUNT(*) FROM folders WHERE owner = ?1 AND recovery IS NOT NULL", &ro), 1);
        assert_eq!(srv_count("SELECT COUNT(*) FROM connections WHERE folder_id = ?1", &area), 1);

        // Der Administrator per veränderter Datei: weder hineinschreiben noch sich freigeben noch
        // die Wiederherstellung tauschen
        let forged = [
            (
                format!("INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('{}', '{area}', x'00', 't', 'admin')", uuid::Uuid::new_v4()),
                "persönlichen Bereich einer anderen Person",
            ),
            (
                format!("INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('{area}', '{admin}', x'00', 1, '{admin}', 't')"),
                "Freigaben gibt es dort nicht",
            ),
            (format!("UPDATE folders SET recovery = x'00' WHERE id = '{area}'"), "persönlichen Bereich einer anderen Person"),
        ];
        let before = std::fs::read(e.srv_file()).unwrap();
        for (sql, why) in &forged {
            let err = a
                .mutate(|st| {
                    st.db().write(|tx, ctx| {
                        tx.execute(sql, []).map_err(|e| e.to_string())?;
                        ctx.audit(tx, "Test", "Ordner", &area, "")
                    })
                })
                .expect_err(&format!("manipulierte Datei angenommen: {sql}"));
            assert!(err.kind == Kind::Rejected && err.contains(why), "{sql}: {err}");
        }
        assert_eq!(std::fs::read(e.srv_file()).unwrap(), before, "Server-Datei unverändert");

        // Reset: gesperrt, und vor dem eigenen Wechsel nimmt der Server keine Änderung am Bereich an
        FileOps::reset_password(&a, &ro, "neu-start-1").unwrap();
        drop(s);
        let s = online(e.open_as(&e.dir.join("pc-ro-2"), "ro", Secret::Login(login("neu-start-1")), OtpInput::default()));
        assert!(matches!(FileOps::personal_state(&s), PersonalState::Locked { .. }));
        let err = s
            .mutate(|st| {
                st.db().write(|tx, ctx| {
                    tx.execute("UPDATE group_access SET wrapped = x'00' WHERE folder_id = ?1", [&area]).map_err(|e| e.to_string())?;
                    ctx.audit(tx, "Test", "Ordner", &area, "")
                })
            })
            .expect_err("Freigabe des Bereichs vor dem eigenen Wechsel getauscht");
        assert!(err.kind == Kind::Rejected && err.contains("Kennwortwechsel"), "{err}");
        FileOps::change_own_password(&s, &login("neu-start-1"), "ro-kennwort-3").unwrap();
        // Falscher Code: scheitert vor jedem Schreiben, nichts hochgeladen, der Text bleibt, wie er ist
        let err = FileOps::restore_personal_area_with_code(&s, "AAAA-BBBB-CCCC-DDDD-EEEE-FFFF-GG").unwrap_err();
        assert!(err == "Der Wiederherstellungscode passt nicht." || err == "The recovery code does not match.", "{err}");
        assert!(!RemoteOps::upload_tried(&s), "nichts hochgeladen");
        // Höchste Schlüsselgeneration des Bereichs laut Protokoll am Server
        let srv_gen = || -> i64 {
            let c = rusqlite::Connection::open(e.srv_file()).unwrap();
            let mut st = c.prepare("SELECT key_group FROM audit WHERE object_id = ?1 AND key_group IS NOT NULL").unwrap();
            let groups: Vec<String> = st.query_map([&area], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
            groups.iter().filter_map(|g| g.rsplit('#').next()?.parse().ok()).max().unwrap_or(-1)
        };
        assert_eq!(srv_gen(), 0);
        // Nach dem Reset ohne Schlüsseldatei entfällt die Bindung: neuer Schlüssel, neuer Code
        let code = FileOps::restore_personal_area(&s, &hash).expect("Wiederherstellen mit Schlüsseldatei");
        assert!(code.is_some(), "neuer Code beim Wiederherstellen");
        assert_eq!(srv_gen(), 1);
        assert_eq!(FileOps::personal_state(&s), PersonalState::Open(area.clone()));
        assert_eq!(names(&s), ["Privat"]);
        assert_eq!(e.srv_audit_count("Persönlichen Bereich wiederhergestellt"), 1);
        FileOps::verify_audit(&s).unwrap();
        // Neue Schlüsseldatei: `recovery` folgt ihr im selben Upload
        let with_recovery = "SELECT COUNT(*) FROM folders WHERE id = ?1 AND recovery IS NOT NULL";
        assert_eq!(srv_count(with_recovery, &area), 0, "nach dem Reset ohne Schlüsseldatei");
        let (h2, h3) = (vec![8u8; 32], vec![9u8; 32]);
        // Neue Schlüsseldatei: neuer Schlüssel des Bereichs und neuer Code im selben Upload
        let (_, code) = FileOps::set_own_keyfile(&s, &login("ro-kennwort-3"), Some(h2.clone())).expect("Schlüsseldatei mit Bereich");
        assert!(code.is_some(), "neuer Wiederherstellungscode");
        assert_eq!(srv_count(with_recovery, &area), 1);
        assert_eq!(srv_gen(), 2, "neue Schlüsselgeneration am Server");
        // Zweiter Reset, diesmal vor dem Pflichtwechsel eine neue Schlüsseldatei (selbst bestätigt,
        // hängt aber noch am Startkennwort): Wiederherstellen erst nach dem Pflichtwechsel
        FileOps::reset_password(&a, &ro, "neu-start-2").unwrap();
        drop(s);
        let s = online(e.open_as(&e.dir.join("pc-ro-3"), "ro", Secret::Login(login("neu-start-2")), OtpInput::default()));
        FileOps::set_own_keyfile(&s, &login("neu-start-2"), Some(h3.clone())).unwrap();
        assert!(s.me().must_change);
        assert_eq!(FileOps::restore_personal_area(&s, &h2).err(), Some(crate::dbfile::personal::need_own_key()), "vor dem Pflichtwechsel");
        let kf3 = Login { password: "neu-start-2".into(), keyfile: Some(h3.clone()), ..Default::default() };
        FileOps::change_own_password(&s, &kf3, "ro-kennwort-4").expect("Pflichtwechsel mit gesperrtem Bereich");
        // Gesperrt: die neue Schlüsseldatei h3 brachte keinen neuen Schlüssel. Das Wiederherstellen mit
        // der ersetzten h2 bindet an h3, also neuer Schlüssel und neuer Code
        assert_eq!(srv_gen(), 2);
        let code = FileOps::restore_personal_area(&s, &h2).expect("Wiederherstellen nach dem Pflichtwechsel");
        assert!(code.is_some(), "neuer Code nach Bindungswechsel");
        assert_eq!(srv_gen(), 3);
        assert_eq!(FileOps::personal_state(&s), PersonalState::Open(area.clone()));
        let again = Login { password: "ro-kennwort-4".into(), keyfile: Some(h3.clone()), ..Default::default() };
        let fresh = online(e.open_as(&e.dir.join("pc-ro-4"), "ro", Secret::Login(again), OtpInput::default()));
        assert_eq!(names(&fresh), ["Privat"]);
        // Neuer Code über den Server: noch eine Generation, ein anderer PC liest weiter alles
        FileOps::new_recovery_code(&fresh).expect("neuer Code über den Server");
        assert_eq!(e.srv_audit_count("Wiederherstellungscode erneuert"), 1);
        assert_eq!(srv_gen(), 4);
        FileOps::verify_audit(&fresh).unwrap();
        drop(fresh);
        let again = Login { password: "ro-kennwort-4".into(), keyfile: Some(h3.clone()), ..Default::default() };
        let other_pc = online(e.open_as(&e.dir.join("pc-ro-5"), "ro", Secret::Login(again), OtpInput::default()));
        assert_eq!(names(&other_pc), ["Privat"]);
        drop(other_pc);

        // Entfernen mit Verwerfen
        FileOps::update_user(&a, &ro, "ro", Role::Reader, AccountState::Blocked, Required::default()).expect("Sperren mit Bereich");
        FileOps::remove_user(&a, &ro, true).expect("Entfernen mit Verwerfen");
        assert_eq!(srv_count("SELECT COUNT(*) FROM folders WHERE id = ?1", &area), 0);
        assert_eq!(srv_count("SELECT COUNT(*) FROM connections WHERE folder_id = ?1", &area), 0);
        assert_eq!(e.srv_audit_count("Persönlichen Bereich verworfen"), 1);
        FileOps::verify_audit(&a).unwrap();

        // Datei aus einer älteren Version ohne die Spalten: das nächste Schreiben rüstet sie nach
        let old = Env::with_file("persoenlich-alt", |p| {
            rusqlite::Connection::open(p).unwrap().execute_batch("ALTER TABLE folders DROP COLUMN escrow; ALTER TABLE folders DROP COLUMN recovery_code; ALTER TABLE folders DROP COLUMN recovery;").unwrap();
        });
        let srv_cols = || -> Vec<String> {
            let c = rusqlite::Connection::open(old.srv_file()).unwrap();
            let mut st = c.prepare("PRAGMA table_info(folders)").unwrap();
            st.query_map([], |r| r.get(1)).unwrap().collect::<Result<_, _>>().unwrap()
        };
        assert!(!srv_cols().iter().any(|c| c.starts_with("recovery")));
        let a2 = old.online(&old.a);
        a2.save_connection(&conn("Neu")).expect("nachgerüstete Datei abgelehnt");
        assert!(srv_cols().iter().any(|c| c == "recovery") && srv_cols().iter().any(|c| c == "recovery_code"), "{:?}", srv_cols());
        assert_eq!(old.server_names(), ["Neu"]);
    }

    /// Über den Server: ein veralteter Ordner (Cache vor dem Verschieben) behält beim Speichern den
    /// neuen Ort. Ein Bearbeiter mit "darf ändern" in A legt A nicht in den Papierkorb, sein
    /// Bereinigen geht durch (ohne und mit A im Papierkorb), das des Administrators nimmt A samt
    /// Freigaben mit.
    #[test]
    fn stale_save_and_purge_through_server() {
        short_limits();
        let e = Env::new("bereinigen");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "ed", "ed", Role::Editor, Required::default(), START).unwrap();
        let ed = FileOps::users(&a).into_iter().find(|u| u.username == "ed").unwrap().id;
        let (fa, fm, mut fx) = (Folder::new(ROOT_FOLDER, "A"), Folder::new(ROOT_FOLDER, "M"), Folder::new(ROOT_FOLDER, "X"));
        for f in [&fa, &fm, &fx] {
            a.save_folder(f).unwrap();
        }
        FileOps::set_folder_access(&a, &fa.id, true, vec![(ed.clone(), true)]).unwrap();
        let s_ed = online(e.open_as(&e.dir.join("pc-ed"), "ed", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s_ed, &login(START), NEU).unwrap();
        assert!(FileOps::can_edit_in(&s_ed, &fa.id));
        // Gibt auch die Sperre des Kennwortwechsels frei (die läuft sonst erst am Server ab)
        let mut c = conn("Weg");
        c.deleted = true;
        s_ed.save_connection(&c).unwrap();

        // Veraltet: M im Cache des Bearbeiters noch in der Wurzel
        let mut stale = s_ed.load_folders().into_iter().find(|f| f.id == fm.id).unwrap();
        FileOps::move_folder(&a, &fm.id, &fa.id, 0).unwrap();
        stale.name = "M neu".into();
        s_ed.save_folder(&stale).unwrap();
        assert_eq!(poll_now(&a), Poll::Changed);
        let m2 = a.load_folders().into_iter().find(|f| f.id == fm.id).unwrap();
        assert_eq!((m2.parent, m2.name), (fa.id.clone(), "M neu".to_string()));
        assert_eq!(FileOps::scope_of(&a, &fm.id), Some(fa.id.clone()));

        // A in den Papierkorb: nur Administratoren
        let mut binned = s_ed.load_folders().into_iter().find(|f| f.id == fa.id).unwrap();
        binned.deleted = true;
        assert!(FileOps::check_delete_folder(&s_ed, &fa.id).is_err());
        assert!(s_ed.save_folder(&binned).is_err());
        // Bereinigen des Bearbeiters ohne geschützte Ordner im Papierkorb
        fx.deleted = true;
        s_ed.save_folder(&fx).unwrap();
        assert_eq!(s_ed.purge_deleted().unwrap(), 2);
        // A im Papierkorb (Administrator): der Bearbeiter bereinigt daran vorbei
        let mut a_bin = a.load_folders().into_iter().find(|f| f.id == fa.id).unwrap();
        a_bin.deleted = true;
        a.save_folder(&a_bin).unwrap();
        let mut c2 = conn("Weg 2");
        c2.deleted = true;
        s_ed.save_connection(&c2).unwrap();
        assert_eq!(s_ed.purge_deleted().unwrap(), 1);
        // Der Administrator entfernt A erst, wenn darin nichts mehr liegt
        let mut m3 = a.load_folders().into_iter().find(|f| f.id == fm.id).unwrap();
        m3.deleted = true;
        a.save_folder(&m3).unwrap();
        let srv_grants = || -> i64 {
            rusqlite::Connection::open(e.srv_file()).unwrap().query_row("SELECT COUNT(*) FROM group_access WHERE folder_id = ?1", [&fa.id], |r| r.get(0)).unwrap()
        };
        assert!(srv_grants() > 0);
        assert_eq!(a.purge_deleted().unwrap(), 2);
        assert_eq!(srv_grants(), 0);
        FileOps::verify_audit(&a).unwrap();
        assert_eq!(poll_now(&s_ed), Poll::Changed);
        FileOps::verify_audit(&s_ed).unwrap();
    }

    /// Ein Kollege, dessen Sitzung noch den alten Datenbankschlüssel hat, speichert nach dem
    /// Erneuern, ohne vorher abzufragen: `mutate` holt den neuen Stand, übernimmt den Schlüssel aus
    /// `key_box`, und die Änderung kommt an.
    #[test]
    fn colleague_adopts_and_keeps_change() {
        use crate::dbfile::file::{Required, Role};
        short_limits();
        let e = Env::new("kollege-uebernimmt");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "ed", "ed", Role::Editor, Required::default(), START).unwrap();
        let s_ed = online(e.open_as(&e.b, "ed", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s_ed, &login(START), NEU).unwrap();
        s_ed.save_connection(&conn("Vorher")).unwrap();
        let r = FileOps::rotate_db_key(&a).unwrap();
        assert_eq!((r.delivered, r.locked), (2, 0));
        s_ed.save_connection(&conn("Nachher")).unwrap();
        assert_eq!(s_ed.inner.db().key().0, a.inner.db().key().0, "Sitzung hat den neuen Schlüssel nicht übernommen");
        assert_eq!(names(&s_ed), ["Nachher", "Vorher"]);
        let c = e.dir.join("pc-c");
        let dritter = online(e.open_as(&c, "ed", Secret::Login(login(NEU)), OtpInput::default()));
        assert_eq!(names(&dritter), ["Nachher", "Vorher"]);
        assert_eq!(e.server_names(), ["Nachher", "Vorher"]);
        FileOps::verify_audit(&dritter).unwrap();
    }

    /// Dasselbe mit der Abfrage: sie übernimmt den neuen Schlüssel, die Datenbank bleibt offen und
    /// der Kollege liest, was der Administrator danach gespeichert hat.
    #[test]
    fn colleague_poll_adopts() {
        use crate::dbfile::file::{Required, Role};
        short_limits();
        let e = Env::new("kollege-abfrage");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "ed", "ed", Role::Editor, Required::default(), START).unwrap();
        let s_ed = online(e.open_as(&e.b, "ed", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s_ed, &login(START), NEU).unwrap();
        s_ed.save_connection(&conn("Vorher")).unwrap();
        FileOps::rotate_db_key(&a).unwrap();
        a.save_connection(&conn("Nachher")).unwrap();
        assert_eq!(poll_now(&s_ed), Poll::Changed);
        assert!(!s_ed.offline());
        assert_eq!(names(&s_ed), ["Nachher", "Vorher"]);
        FileOps::verify_audit(&s_ed).unwrap();
    }

    /// Scheitert der Upload des Erneuerns, gilt in der Sitzung wieder der alte Schlüssel, der zur
    /// zurückgespielten Datei passt: der Administrator liest alles, und ein zweiter Versuch geht durch.
    #[test]
    fn rotation_upload_fails_keeps_working() {
        short_limits();
        let mut e = Env::new("erneuern-upload");
        let a = e.online(&e.a);
        a.save_connection(&conn("Alt")).unwrap();
        let k0 = a.inner.db().key();
        let h = e.handle.take().unwrap();
        a.set_before_upload(move || h.stop());
        let err = FileOps::rotate_db_key(&a).unwrap_err();
        assert!(err.kind == Kind::Offline, "{err}");
        assert_eq!(a.inner.db().key().0, k0.0, "Schlüssel passt nicht zur zurückgespielten Datei");
        assert_eq!(names(&a), ["Alt"]);
        assert_eq!(poll_now(&a), Poll::WentOffline);
        e.restart();
        assert_eq!(poll_now(&a), Poll::BackOnline);
        assert_eq!(names(&a), ["Alt"]);
        a.save_connection(&conn("Zwischen")).unwrap();
        let r = FileOps::rotate_db_key(&a).unwrap();
        assert_eq!(r.delivered, 1);
        assert_ne!(a.inner.db().key().0, k0.0);
        assert_eq!(e.server_names(), ["Alt", "Zwischen"]);
        FileOps::verify_audit(&a).unwrap();
    }

    /// Notfallschlüssel über den Server: ein angemeldeter Bearbeiter mit Bereich hinterlegt nach dem
    /// nächsten Abgleich; die nächste Anmeldung lädt dann nichts hoch, nach einem Wechsel des
    /// Notfallschlüssels holt sie es nach.
    #[test]
    fn escrow_catch_up_over_server() {
        use crate::dbfile::escrow::{new_escrow_file, parse_escrow_file};
        use crate::dbfile::file::{Required, Role};
        short_limits();
        let e = Env::new("notfall");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "ed", "ed", Role::Editor, Required::default(), START).unwrap();
        let s_ed = online(e.open_as(&e.b, "ed", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s_ed, &login(START), NEU).unwrap();
        FileOps::create_personal_area(&s_ed).unwrap();
        let area = FileOps::personal_area(&s_ed).expect("Bereich offen");
        let srv_escrow = || -> Option<Vec<u8>> {
            rusqlite::Connection::open(e.srv_file()).unwrap().query_row("SELECT escrow FROM folders WHERE id = ?1", [&area], |r| r.get(0)).unwrap()
        };
        let escrowed_for = |file: &[u8]| {
            let box_pub = parse_escrow_file(file).ok().expect("Notfalldatei").box_pub();
            srv_escrow().is_some_and(|b| b.len() > 64 && b[..32] == box_pub[..])
        };
        let rev = || std::fs::read(e.dir.join("srv").join("team.rev")).unwrap();
        assert!(srv_escrow().is_none());
        let (f1, f2) = (new_escrow_file(), new_escrow_file());
        FileOps::set_escrow(&a, &f1, None).unwrap();
        assert!(FileOps::escrow_info(&a).is_some_and(|i| i.confirmed));
        assert!(srv_escrow().is_none());
        // Abgleich: übernimmt den Notfallschlüssel und hinterlegt
        assert_eq!(poll_now(&s_ed), Poll::Changed);
        assert!(escrowed_for(&f1), "nach dem Abgleich nicht hinterlegt");
        assert_eq!(e.srv_audit_count("Notfallzugriff hinterlegt"), 1);
        assert!(!s_ed.inner.db().escrow_pending());
        drop(s_ed);
        // Nächste Anmeldung: alles hinterlegt, kein Upload
        let before = rev();
        let s2 = online(e.open_as(&e.dir.join("pc-ed-2"), "ed", Secret::Login(login(NEU)), OtpInput::default()));
        assert_eq!(FileOps::personal_area(&s2), Some(area.clone()));
        assert_eq!(rev(), before, "Anmeldung hat hochgeladen");
        drop(s2);
        // Gewechselt, während das Konto nicht angemeldet war: die Anmeldung holt es nach
        FileOps::set_escrow(&a, &f2, Some(&f1)).unwrap();
        let s3 = online(e.open_as(&e.dir.join("pc-ed-3"), "ed", Secret::Login(login(NEU)), OtpInput::default()));
        assert!(escrowed_for(&f2), "bei der Anmeldung nicht nachgeholt");
        assert_eq!(e.srv_audit_count("Notfallzugriff hinterlegt"), 2);
        FileOps::verify_audit(&s3).unwrap();
    }

    /// Übernehmen über den Server: der Administrator übernimmt mit der Notfalldatei den Bereich
    /// eines gesperrten Bearbeiters, ein zweiter Administrator sieht den Ordner nach dem Abgleich
    /// und liest darin.
    #[test]
    fn takeover_over_server() {
        use crate::dbfile::escrow::new_escrow_file;
        use crate::dbfile::file::{Required, Role};
        short_limits();
        let e = Env::new("uebernehmen");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "ed", "ed", Role::Editor, Required::default(), START).unwrap();
        FileOps::add_user(&a, "adm2", "adm2", Role::Admin, Required::default(), START).unwrap();
        let adm2 = online(e.open_as(&e.dir.join("pc-adm2"), "adm2", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&adm2, &login(START), NEU).unwrap();
        let file = new_escrow_file();
        FileOps::set_escrow(&a, &file, None).unwrap();
        let s_ed = online(e.open_as(&e.b, "ed", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s_ed, &login(START), NEU).unwrap();
        FileOps::create_personal_area(&s_ed).unwrap();
        let area = FileOps::personal_area(&s_ed).expect("Bereich offen");
        let mut c = Connection::new(&area, Protocol::Rdp);
        c.name = "Privat-01".into();
        s_ed.save_connection(&c).unwrap();
        drop(s_ed);
        let ed_id = FileOps::users(&a).into_iter().find(|u| u.username == "ed").expect("Konto ed").id;
        FileOps::update_user(&a, &ed_id, "ed", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        assert_eq!(FileOps::takeover_personal_area(&a, &ed_id, &file), Ok(area.clone()));
        let owner: Option<String> = rusqlite::Connection::open(e.srv_file()).unwrap().query_row("SELECT owner FROM folders WHERE id = ?1", [&area], |r| r.get(0)).unwrap();
        assert_eq!(owner, None, "am Server nicht übernommen");
        assert_eq!(e.srv_audit_count("Persönlichen Bereich übernommen"), 1);
        // Der zweite Administrator sieht ihn nach dem Abgleich und liest darin
        assert_eq!(poll_now(&adm2), Poll::Changed);
        let f = adm2.load_folders().into_iter().find(|f| f.id == area).expect("Ordner sichtbar");
        assert!(f.taken_over);
        assert!(adm2.load_connections().iter().any(|x| x.id == c.id && x.name == "Privat-01"));
        FileOps::verify_audit(&adm2).unwrap();
    }

    // Superadmin über den Server: Kennwort und Hash der Schlüsseldatei
    const SA_PW: &str = "superadmin-kennwort-1";

    fn sa_login(pw: &str, keyfile: &[u8]) -> Login {
        Login { password: pw.into(), keyfile: Some(keyfile.to_vec()), ..Default::default() }
    }

    /// Superadmin am Server angemeldet, frischer PC.
    fn sa_online(e: &Env, pw: &str, keyfile: &[u8]) -> RemoteStore {
        let pc = e.dir.join(format!("pc-sa-{}", uuid::Uuid::new_v4()));
        online(e.open_as(&pc, "superadmin", Secret::Login(sa_login(pw, keyfile)), OtpInput::default()))
    }

    /// `meta.superadmin` in der Datei des Servers
    fn srv_superadmin(e: &Env) -> serde_json::Value {
        let json: String = rusqlite::Connection::open(e.srv_file()).unwrap().query_row("SELECT value FROM meta WHERE key = 'superadmin'", [], |r| r.get(0)).unwrap();
        serde_json::from_str(&json).unwrap()
    }

    /// Aktivieren, selbst das Kennwort ändern und neu einrichten über den Server, jeweils am
    /// Server angenommen.
    #[test]
    fn activate_superadmin_over_server() {
        use crate::dbfile::escrow::new_escrow_file;
        short_limits();
        let e = Env::new("superadmin");
        let a = e.online(&e.a);
        let file = new_escrow_file();
        FileOps::set_escrow(&a, &file, None).unwrap();
        let k = crate::dbfile::crypto::random_bytes(32);
        FileOps::activate_superadmin(&a, &file, SA_PW, &k).unwrap();
        assert_eq!(e.srv_audit_count("Superadmin aktiviert"), 1);
        assert_eq!(srv_superadmin(&e)["gen"].as_u64(), Some(1));
        // Er selbst ändert sein Kennwort
        let sa = sa_online(&e, SA_PW, &k);
        assert!(FileOps::superadmin_info(&sa).is_some_and(|i| i.valid));
        FileOps::change_own_password(&sa, &sa_login(SA_PW, &k), "eigenes-kennwort-2").unwrap();
        drop(sa);
        drop(sa_online(&e, "eigenes-kennwort-2", &k));
        // Neu einrichten durch den Administrator, nach dem Abgleich
        assert_eq!(poll_now(&a), Poll::Changed);
        let k2 = crate::dbfile::crypto::random_bytes(32);
        FileOps::reset_superadmin(&a, &file, "neues-kennwort-3", &k2).unwrap();
        assert_eq!(e.srv_audit_count("Superadmin neu eingerichtet"), 1);
        assert_eq!(srv_superadmin(&e)["gen"].as_u64(), Some(2));
        let sa = sa_online(&e, "neues-kennwort-3", &k2);
        assert!(FileOps::superadmin_info(&sa).is_some_and(|i| i.valid && i.gen == 2));
        FileOps::verify_audit(&sa).unwrap();
    }

    /// Datenbankschlüssel erneuern mit Superadmin über den Server: er bekommt den neuen Schlüssel
    /// zugestellt und liest danach.
    #[test]
    fn rekey_db_with_superadmin_over_server() {
        use crate::dbfile::escrow::new_escrow_file;
        short_limits();
        let e = Env::new("superadmin-erneuern");
        let a = e.online(&e.a);
        let file = new_escrow_file();
        FileOps::set_escrow(&a, &file, None).unwrap();
        let k = crate::dbfile::crypto::random_bytes(32);
        FileOps::activate_superadmin(&a, &file, SA_PW, &k).unwrap();
        a.save_connection(&conn("Vorher")).unwrap();
        let r = FileOps::rotate_db_key(&a).unwrap();
        assert_eq!(r.delivered, 2);
        let sa = sa_online(&e, SA_PW, &k);
        assert_eq!(names(&sa), ["Vorher"]);
        assert_eq!(sa.inner.db().key().0, a.inner.db().key().0);
        assert!(FileOps::superadmin_info(&sa).is_some_and(|i| i.valid));
    }

    /// Notfallschlüssel wechseln über den Server: der Eintrag wird im selben Upload neu
    /// unterschrieben und gilt danach; neu einrichten geht dann mit der neuen Notfalldatei.
    #[test]
    fn escrow_change_resigns_superadmin_over_server() {
        use crate::dbfile::escrow::new_escrow_file;
        short_limits();
        let e = Env::new("superadmin-wechsel");
        let a = e.online(&e.a);
        let (f1, f2) = (new_escrow_file(), new_escrow_file());
        FileOps::set_escrow(&a, &f1, None).unwrap();
        let k = crate::dbfile::crypto::random_bytes(32);
        FileOps::activate_superadmin(&a, &f1, SA_PW, &k).unwrap();
        let before = srv_superadmin(&e);
        FileOps::set_escrow(&a, &f2, Some(&f1)).unwrap();
        let now = srv_superadmin(&e);
        assert_eq!((&now["id"], &now["gen"], &now["auth"]), (&before["id"], &before["gen"], &before["auth"]));
        assert_ne!(now["sig"], before["sig"], "am Server nicht neu unterschrieben");
        let sa = sa_online(&e, SA_PW, &k);
        assert!(FileOps::superadmin_info(&sa).is_some_and(|i| i.valid && i.gen == 1));
        drop(sa);
        FileOps::reset_superadmin(&a, &f2, "neues-kennwort-3", &crate::dbfile::crypto::random_bytes(32)).unwrap();
        assert_eq!(srv_superadmin(&e)["gen"].as_u64(), Some(2));
    }

    /// Daten der Zeile von `user_id` in `user_prefs` der Datei des Servers; `None` ohne Zeile
    /// oder ohne Tabelle
    fn srv_prefs(e: &Env, user_id: &str) -> Option<Vec<u8>> {
        use rusqlite::OptionalExtension;
        let c = rusqlite::Connection::open(e.srv_file()).unwrap();
        let table: bool = c.query_row("SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'user_prefs'", [], |r| r.get(0)).unwrap();
        if !table {
            return None;
        }
        c.query_row("SELECT data FROM user_prefs WHERE user_id = ?1", [user_id], |r| r.get(0)).optional().unwrap()
    }

    fn favorites(s: &RemoteStore) -> Vec<String> {
        FileOps::own_prefs(s).favorites
    }

    /// Ein Favorit geht ohne Protokolleintrag zum Server; ein zweiter PC desselben Kontos sieht ihn
    /// nach `poll`, ein dritter gleich beim Öffnen. Ohne Änderung wird nichts hochgeladen.
    #[test]
    fn favorites_through_server() {
        let e = Env::new("favoriten");
        let a = e.online(&e.a);
        let b = e.online(&e.b);
        let me = a.me().id;
        let head = a.inner.db().audit_head();
        a.set_favorite("c1", true).expect("Favorit setzen");
        assert_eq!(a.inner.db().audit_head(), head, "kein Protokolleintrag");
        assert!(srv_prefs(&e, &me).is_some(), "Zeile am Server");
        assert_eq!(favorites(&a), ["c1"]);
        assert_eq!(poll_now(&b), Poll::Changed);
        assert_eq!(favorites(&b), ["c1"]);
        let c = e.online(&e.dir.join("pc-c"));
        assert_eq!(favorites(&c), ["c1"]);
        drop(c);

        // Entfernen auf B kommt ebenso bei A an
        b.set_favorite("c1", false).unwrap();
        assert_eq!(poll_now(&a), Poll::Changed);
        assert!(favorites(&a).is_empty());

        // Ohne Änderung: keine neue Fassung am Server
        let before = std::fs::read(e.srv_file()).unwrap();
        let rev = a.revision.borrow().clone();
        a.set_favorite("c1", false).unwrap();
        assert_eq!(*a.revision.borrow(), rev);
        assert_eq!(std::fs::read(e.srv_file()).unwrap(), before);
        assert_no_temp(&e.a);
    }

    fn set_window(p: &mut crate::dbfile::prefs::Prefs) -> bool {
        let w = crate::rdp_personal::WindowVals { smart_sizing: true, ..Default::default() };
        let changed = p.rdp_default.window.as_ref() != Some(&w);
        p.rdp_default.window = Some(w);
        changed
    }

    /// Der persönliche RDP-Standard geht über `update_prefs` zum Server und ist für einen zweiten PC
    /// desselben Kontos lesbar; ohne Änderung wird nichts hochgeladen.
    #[test]
    fn rdp_default_through_server() {
        let e = Env::new("rdp-standard");
        let a = e.online(&e.a);
        let me = a.me().id;
        FileOps::update_prefs(&a, &mut set_window).expect("Standard setzen");
        assert!(srv_prefs(&e, &me).is_some(), "Zeile am Server");
        let c = e.online(&e.dir.join("pc-c"));
        let w = FileOps::own_prefs(&c).rdp_default.window.expect("zweiter PC liest den Wert");
        assert!(w.smart_sizing);
        drop(c);
        let before = std::fs::read(e.srv_file()).unwrap();
        FileOps::update_prefs(&a, &mut set_window).unwrap();
        assert_eq!(std::fs::read(e.srv_file()).unwrap(), before);
    }

    /// Server fällt während des Hochladens weg: Fehler, die Cache-Kopie bleibt unverändert.
    #[test]
    fn update_prefs_offline_fails() {
        short_limits();
        let mut e = Env::new("prefs-offline");
        let (a, kek) = e.online_kek(&e.a);
        let h = e.handle.take().unwrap();
        a.set_before_upload(move || h.stop());
        let err = FileOps::update_prefs(&a, &mut set_window).expect_err("Upload scheitert");
        assert!(err.kind == Kind::Offline, "{err}");
        assert!(FileOps::own_prefs(&a).rdp_default.window.is_none(), "lokal zurückgerollt");
        drop(a);
        let f = DbFile::open_with_kek(&cache_path(&e.a, &e.url()), "admin", &kek).unwrap();
        assert!(f.own_prefs().rdp_default.window.is_none(), "Cache-Kopie unverändert");
        drop(f);
        assert_no_temp(&e.a);
    }

    /// Nach einem Zurücksetzen durch den Administrator sind die Favoriten des Lesers leer; nach dem
    /// Pflichtwechsel nimmt der Server seine neu unterschriebene Zeile an.
    #[test]
    fn favorites_after_reset_through_server() {
        let e = Env::new("favoriten-reset");
        let a = e.online(&e.a);
        FileOps::add_user(&a, "ro", "ro", Role::Reader, Required::default(), START).unwrap();
        let ro = FileOps::users(&a).into_iter().find(|u| u.username == "ro").unwrap().id;
        let s = online(e.open_as(&e.dir.join("pc-ro"), "ro", Secret::Login(login(START)), OtpInput::default()));
        FileOps::change_own_password(&s, &login(START), NEU).unwrap();
        s.set_favorite("c1", true).expect("Leser setzt Favorit");
        let old = srv_prefs(&e, &ro).expect("Zeile des Lesers am Server");

        FileOps::reset_password(&a, &ro, "neu-start-1").unwrap();
        drop(s);
        let s = online(e.open_as(&e.dir.join("pc-ro-2"), "ro", Secret::Login(login("neu-start-1")), OtpInput::default()));
        assert!(favorites(&s).is_empty(), "nach dem Zurücksetzen leer");
        // Vor dem Pflichtwechsel abgelehnt, ohne Upload
        assert!(s.set_favorite("c2", true).is_err());
        assert!(!RemoteOps::upload_tried(&s), "nichts hochgeladen");
        FileOps::change_own_password(&s, &login("neu-start-1"), "ro-kennwort-3").unwrap();
        assert!(favorites(&s).is_empty());
        s.set_favorite("c2", true).expect("Server nimmt die neue Unterschrift an");
        assert_eq!(favorites(&s), ["c2"]);
        assert_ne!(srv_prefs(&e, &ro).expect("Zeile"), old, "am Server überschrieben");
        drop(s);
        let s = online(e.open_as(&e.dir.join("pc-ro-3"), "ro", Secret::Login(login("ro-kennwort-3")), OtpInput::default()));
        assert_eq!(favorites(&s), ["c2"]);
    }

    /// Server fällt während des Hochladens eines Favoriten weg: Fehler, lokal zurückgerollt, auch
    /// in der Cache-Kopie, danach nur lesend.
    #[test]
    fn favorites_upload_failure_rolls_back() {
        short_limits();
        let mut e = Env::new("favoriten-hochladen");
        let (a, kek) = e.online_kek(&e.a);
        a.set_favorite("c1", true).unwrap();
        let h = e.handle.take().unwrap();
        a.set_before_upload(move || h.stop());
        let err = a.set_favorite("c2", true).expect_err("Upload scheitert");
        assert!(err.kind == Kind::Offline, "{err}");
        assert!(RemoteOps::upload_tried(&a));
        assert_eq!(favorites(&a), ["c1"], "lokal zurückgerollt");
        assert!(a.offline());
        drop(a);
        let f = DbFile::open_with_kek(&cache_path(&e.a, &e.url()), "admin", &kek).unwrap();
        assert_eq!(f.own_prefs().favorites, ["c1"], "Cache-Kopie zurückgerollt");
        drop(f);
        assert_no_temp(&e.a);
    }

    /// B hat "Alt" im Speicher, A benennt um bzw. löscht, B speichert etwas anderes (holt dabei A's
    /// Stand) und danach die alte Fassung aus dem Speicher (`App::connect`): A's Änderung bleibt.
    #[test]
    fn old_state_does_not_undo_others() {
        for delete in [false, true] {
            let e = Env::new("stale");
            let a = e.online(&e.a);
            let b = e.online(&e.b);
            a.save_connection(&conn("Alt")).unwrap();
            poll_now(&b);
            let mut in_memory = b.load_connections().remove(0);
            let mut edit = a.load_connections().remove(0);
            edit.name = "Neu".into();
            edit.deleted = delete;
            a.save_connection(&edit).unwrap();
            b.save_connection(&conn("Zweite")).unwrap();
            poll_now(&b);
            in_memory.con_time += 5;
            b.save_connection(&in_memory).unwrap();
            let c = e.dir.join(format!("pc-{}", uuid::Uuid::new_v4()));
            let got: Vec<(String, bool)> = e.online(&c).load_connections().into_iter().map(|c| (c.name, c.deleted)).filter(|c| c.0 != "Zweite").collect();
            assert_eq!(got, vec![("Neu".to_string(), delete)]);
        }
    }
}
