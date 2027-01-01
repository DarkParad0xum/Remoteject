//! Verbindung zum Remoteject-Server (HTTPS). Die Datenbank bleibt Ende-zu-Ende verschlüsselt;
//! der Server prüft die Anmeldung (Signatur mit dem Signierschlüssel des Kontos) und jede Änderung.

use std::path::Path;
use std::sync::{Arc, Mutex};

use ed25519_dalek::SigningKey;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use super::http::{Client, Fail, Resp};
use crate::dbfile::crypto::{self, SecretKey};
use crate::dbfile::file::{from_hex, signer_for, signer_with_kek, to_hex, Login, LoginInfo};
use super::answer;
use crate::fault::{Fault, Kind};
use crate::i18n::{t, tf};

/// Meldung, wenn eine Neuanmeldung während des Betriebs den OTP-Code verlangt: das Ticket der
/// letzten Anmeldung mit Code ist abgelaufen (7 Tage, `TICKET_SECS` im Server). Danach ist die
/// Datenbank zu (`Poll::Lost`); Entsperren hülfe nicht, das prüft nur lokal das Kennwort.
pub fn otp_expired_text() -> &'static str {
    t(
        "Die OTP-Bestätigung ist abgelaufen. Bitte die Datenbank neu öffnen und den OTP-Code eingeben.",
        "The OTP confirmation has expired. Please open the database again and enter the OTP code.",
    )
}

/// Lesbarer Grund zu einem abgelehnten Zertifikat (`Kind::is_cert`), für Logbuch und Meldungen.
pub fn cert_refusal_text(f: &Fault) -> String {
    match &f.kind {
        Kind::UnknownCert(fp) => tf(
            "Der Server meldet sich mit einem Zertifikat, dem dieser PC nicht vertraut ({}). Vielleicht antwortet unter der Adresse ein anderer Server, etwa ohne VPN.",
            "The server presents a certificate this PC does not trust ({}). Maybe another server answers at this address, for example without VPN.",
            &[fp],
        ),
        _ => f.text.clone(),
    }
}

/// Name einer Datenbank am Server: wie im Server (`valid_name`), 1 bis 64 Zeichen.
fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Server-Adresse und Datenbankname, gespeichert als "https://host/db/name" (Port nur, wenn
/// angegeben).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerTarget {
    pub base: String,
    pub db: String,
}

impl ServerTarget {
    /// Liest "https://host/db/name". Ohne Schema gilt https://. Ein Port gilt nur, wenn er
    /// dasteht, sonst der des Schemas (443, etwa hinter einem Reverse-Proxy); der Standardport
    /// des Servers (8444, Container direkt) kommt nie von selbst dazu.
    pub fn parse(url: &str) -> Result<Self, String> {
        let form = || t("Server-Adresse bitte als https://server/db/name angeben.", "Please give the server address as https://server/db/name.").to_string();
        let (base, db) = url.trim().rsplit_once("/db/").ok_or_else(form)?;
        if !valid_name(db) {
            return Err(t(
                "Datenbankname: 1 bis 64 Zeichen, nur Buchstaben, Ziffern, - und _.",
                "Database name: 1 to 64 characters, only letters, digits, - and _.",
            )
            .into());
        }
        let (scheme, rest) = match base.split_once("://") {
            Some((s, r)) if s.eq_ignore_ascii_case("https") || s.eq_ignore_ascii_case("http") => (s.to_ascii_lowercase(), r),
            Some(_) => return Err(form().into()),
            None => ("https".to_string(), base),
        };
        let rest = rest.trim_end_matches('/');
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if authority.is_empty() || authority.chars().any(|c| c.is_whitespace() || matches!(c, '@' | '?' | '#')) {
            return Err(form().into());
        }
        Ok(ServerTarget { base: format!("{scheme}://{authority}{path}"), db: db.to_string() })
    }

    pub fn url(&self) -> String {
        format!("{}/db/{}", self.base, self.db)
    }

    /// Schlüssel für bestätigte Fingerabdrücke (`known_hosts`).
    pub fn host_id(&self) -> String {
        self.base.clone()
    }

    fn api(&self, action: &str) -> String {
        format!("{}/api/db/{}/{}", self.base, self.db, action)
    }
}

/// Version des Remoteject-Servers unter `base` (`https://host:port`), aus `GET {base}/api/health`.
/// Grundlage der Update-Grenze (`update::server_cap`). `pinned` wie bei `HttpRemote::probe`,
/// leer = Zertifikat aus WebPKI oder Windows-Zertifikatsspeicher.
pub fn server_version(base: &str, pinned: &str) -> Result<String, Fault> {
    let target = ServerTarget { base: base.trim_end_matches('/').to_string(), db: String::new() };
    HttpRemote::new(target, pinned).health_version()
}

/// Fingerabdruck wie `cert_fingerprint` im Server: SHA256:AB:CD:...
fn fingerprint(der: &[u8]) -> String {
    let h = crypto::sha256_plain(der);
    format!("SHA256:{}", h.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"))
}

/// Wurzelzertifikate: öffentliche Stellen und die des Systems (unter Windows etwa eine per
/// Gruppenrichtlinie verteilte Firmen-CA), einmal je Programmlauf geladen.
fn root_store() -> Arc<rustls::RootCertStore> {
    static ROOTS: std::sync::OnceLock<Arc<rustls::RootCertStore>> = std::sync::OnceLock::new();
    ROOTS
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
            Arc::new(roots)
        })
        .clone()
}

/// Prüft das Server-Zertifikat: ohne gespeicherten Fingerabdruck über eine öffentliche oder im
/// System hinterlegte Zertifizierungsstelle (etwa hinter einem Reverse-Proxy), mit gespeichertem
/// Fingerabdruck nur über diesen (selbst signiert).
#[derive(Debug)]
struct PinVerifier {
    pinned: String,
    seen: Arc<Mutex<String>>,
    webpki: Arc<rustls::client::WebPkiServerVerifier>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

/// TLS-Einstellungen mit Fingerabdruck-Prüfung; ein abgelehntes Zertifikat landet in `seen`.
pub fn tls_config(pinned: &str, seen: Arc<Mutex<String>>) -> Arc<rustls::ClientConfig> {
    // ring ist seit rustls 0.23.48 "veraltet", weil ohne Post-Quanten-Schlüsseltausch. Bleibt
    // trotzdem wie im Server: aws-lc-rs braucht zum Bauen cmake und nasm.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(root_store(), provider.clone()).build().expect("Wurzelzertifikate");
    let verifier = PinVerifier { pinned: pinned.to_string(), seen, webpki, provider: provider.clone() };
    Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS-Versionen")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth(),
    )
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fp = fingerprint(end_entity.as_ref());
        if !self.pinned.is_empty() && self.pinned == fp {
            return Ok(ServerCertVerified::assertion());
        }
        // Ist ein Fingerabdruck gespeichert, gilt nur der. Sonst käme ein Zertifikat einer
        // vertrauten CA durch, etwa von einem TLS-Proxy oder einer Firmen-CA.
        if self.pinned.is_empty() && self.webpki.verify_server_cert(end_entity, intermediates, server_name, ocsp, now).is_ok() {
            return Ok(ServerCertVerified::assertion());
        }
        // Nur ein abgelehntes Zertifikat wird gemerkt (für die Bestätigungsfrage oder die Warnung)
        if let Ok(mut s) = self.seen.lock() {
            *s = fp;
        }
        Err(rustls::Error::General(if self.pinned.is_empty() { "Zertifikat unbekannt".into() } else { "Zertifikat geändert".into() }))
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Kodiert einen Query-Wert: alles außer A-Z a-z 0-9 - _ . ~ als %XX (UTF-8).
fn url_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Was der Client zur Anmeldung signiert. Der Server prüft genau diese Nachricht
/// (server/src/lib.rs, `POST session`: `rdpm-auth|{name}|{nonce}`).
fn auth_msg(db: &str, nonce: &str) -> String {
    format!("rdpm-auth|{db}|{nonce}")
}

fn read_file(path: &Path) -> Result<Vec<u8>, Fault> {
    std::fs::read(path).map_err(|err| format!("{} {}: {err}", t("Datei nicht lesbar:", "File not readable:"), path.display()).into())
}

/// Zweiter Faktor für die Anmeldung am Server: der eingegebene Code (leer = keiner) und das Ticket
/// einer früheren Anmeldung mit Code (`databases.json`), mit dem der Server 7 Tage keinen Code
/// verlangt.
#[derive(Clone, Default)]
pub struct OtpInput {
    pub code: String,
    pub ticket: Option<String>,
}

/// Eine vom Server aufgehobene Fassung (`GET versions`): `at` ist der Zeitpunkt (Unix-Sekunden),
/// bis zu dem sie galt.
#[derive(Clone, Debug, serde::Deserialize, PartialEq)]
pub struct OldVersion {
    pub id: String,
    pub at: i64,
    pub size: u64,
}

/// Konto-ID -> letzte Anmeldung am Server (Unix-Sekunden)
pub type LastLogins = std::collections::HashMap<String, i64>;

/// Womit `HttpRemote::connect` anmeldet: Kennwort (und Schlüsseldatei) oder ein gemerkter
/// Kontoschlüssel.
#[derive(Clone)]
pub enum Secret {
    Login(Login),
    Kek(SecretKey),
}

pub struct HttpRemote {
    target: ServerTarget,
    client: Client,
    pinned: String,
    token: Option<String>,
    user_id: String,
    signer: Option<SigningKey>,
    /// OTP-Code für die nächste Anmeldung; gilt nur einmal, danach meldet das Ticket an
    otp: String,
    /// Ticket der letzten Anmeldung mit Code (neu vom Server oder mitgegeben)
    otp_ticket: Option<String>,
    /// Öffentlicher OTP-Schlüssel des Servers aus `/api/health`, nur nach `connect`
    otp_key: Option<Vec<u8>>,
}

impl HttpRemote {
    fn new(target: ServerTarget, pinned: &str) -> Self {
        HttpRemote {
            target,
            client: Client::new(pinned),
            pinned: pinned.to_string(),
            token: None,
            user_id: String::new(),
            signer: None,
            otp: String::new(),
            otp_ticket: None,
            otp_key: None,
        }
    }

    /// Art und Text eines Fehlers; ein unbekanntes Zertifikat wird zur Bestätigungsfrage, ein geändertes
    /// zur Warnung.
    fn fault(&self, f: Fail) -> Fault {
        let offline = |why: &str| Fault::new(Kind::Offline, format!("{} {}: {why}", t("Keine Verbindung zum Server", "No connection to the server"), self.target.base));
        match f {
            // Antwort eines Reverse-Proxys, dessen Server dahinter nicht läuft
            Fail::Status(code @ 502..=504, v) => offline(&answer::fault(code, &v)),
            Fail::Status(code, v) => answer::fault(code, &v),
            Fail::Foreign(code) => offline(&format!("{} (HTTP {code})", t("Unter der Adresse antwortet kein Remoteject-Server", "No Remoteject server answers at this address"))),
            Fail::TooLarge(_) => t("Antwort des Servers zu groß.", "Server response too large.").into(),
            Fail::Transport(msg) => {
                let fp = self.client.rejected_fingerprint();
                if fp.is_empty() || fp == self.pinned {
                    return offline(&msg);
                }
                if self.pinned.is_empty() {
                    let text = tf("Unbekanntes Zertifikat ({}).", "Unknown certificate ({}).", &[&fp]);
                    return Fault::new(Kind::UnknownCert(fp), text);
                }
                Fault::new(
                    Kind::ChangedCert,
                    format!(
                        "{}\n{} {}\n{} {fp}\n{}",
                        t("Achtung: Der Server meldet sich mit einem anderen Zertifikat als bisher.", "Warning: The server presents a different certificate than before."),
                        t("Gespeichert:", "Stored:"),
                        self.pinned,
                        t("Jetzt:", "Now:"),
                        t("Das kann ein neues Zertifikat sein oder ein Angriff. Verbindung abgebrochen.", "This can be a new certificate or an attack. Connection aborted."),
                    ),
                )
            }
        }
    }

    fn get_json(&self, url: &str) -> Result<serde_json::Value, Fault> {
        self.client.send("GET", url, &[], None).map_err(|f| self.fault(f))?.json()
    }

    /// Prüft Erreichbarkeit und Zertifikat (für Dialoge vor dem Anmelden).
    pub fn probe(target: &ServerTarget, pinned: &str) -> Result<(), Fault> {
        HttpRemote::new(target.clone(), pinned).health()
    }

    /// Wie `probe`, dazu ob es die Datenbank auf dem Server gibt (`exists` braucht keine
    /// Anmeldung). Für Datei > Datenbank auf Server öffnen, damit kein vertippter Name in die
    /// Liste kommt.
    pub fn probe_db(target: &ServerTarget, pinned: &str) -> Result<(), Fault> {
        let r = HttpRemote::new(target.clone(), pinned);
        r.health()?;
        if !r.exists()? {
            return Err(tf("Die Datenbank {} gibt es auf diesem Server nicht.", "The database {} does not exist on this server.", &[&target.db]).into());
        }
        Ok(())
    }

    /// Läuft unter der Adresse ein Remoteject-Server?
    fn health(&self) -> Result<(), Fault> {
        self.health_version().map(|_| ())
    }

    /// Wie `health`, liefert dazu die Version des Servers. Gegenstück: die Health-Route in
    /// `server/src/lib.rs` (`{"ok":true,"server":"rdpm-server","version":...,"otp_key":...}`);
    /// ändert sich ihre Antwort, muss das hier mit.
    fn health_version(&self) -> Result<String, Fault> {
        self.health_json()?["version"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| t("Der Server meldet keine Version.", "The server does not report a version.").into())
    }

    fn health_json(&self) -> Result<serde_json::Value, Fault> {
        let v = self.get_json(&format!("{}/api/health", self.target.base))?;
        if v["server"].as_str() != Some("rdpm-server") {
            return Err(Fault::new(
                Kind::Offline,
                format!(
                    "{} {}: {}",
                    t("Keine Verbindung zum Server", "No connection to the server"),
                    self.target.base,
                    t("Unter dieser Adresse läuft kein Remoteject-Server.", "No Remoteject server is running at this address.")
                ),
            ));
        }
        Ok(v)
    }

    /// Weist der Server pausierte Konten ab (`account_pause` in `/api/health`, nach 1.3.3)?
    pub fn can_pause(target: &ServerTarget, pinned: &str) -> Result<bool, Fault> {
        Ok(HttpRemote::new(target.clone(), pinned).health_json()?["account_pause"].as_bool() == Some(true))
    }

    /// Öffentlicher OTP-Schlüssel des Servers (`otp_key`, 32 Byte als Hex), `None` ohne.
    fn health_otp_key(&self) -> Result<Option<Vec<u8>>, Fault> {
        Ok(self.health_json()?["otp_key"].as_str().and_then(from_hex).filter(|k| k.len() == 32))
    }

    /// OTP-Schlüssel des Servers ohne Anmeldung, für eine Verbindung aus `for_signer`.
    pub fn otp_key_of(target: &ServerTarget, pinned: &str) -> Result<Option<Vec<u8>>, Fault> {
        HttpRemote::new(target.clone(), pinned).health_otp_key()
    }

    /// Meldet ein Konto an. Liefert dazu den Signierschlüssel und, bei Anmeldung mit Kennwort,
    /// den Kontoschlüssel (KEK) zum Merken auf diesem PC. Falsches Kennwort und unbekanntes
    /// Konto: `BadLogin`. Verlangt der Server einen OTP-Code: `NeedOtp`, falscher Code
    /// `BadOtp`. Prüft der Server keinen Code (Konto ohne `otp_server`), zählt `otp` nicht.
    pub fn connect(target: ServerTarget, pinned: &str, username: &str, secret: Secret, otp: &OtpInput) -> Result<(HttpRemote, SigningKey, Option<SecretKey>), Fault> {
        let mut r = HttpRemote::new(target, pinned);
        let v = r.get_json(&format!("{}?user={}", r.target.api("login-info"), url_encode(username.trim())))?;
        let hx = |k: &str| from_hex(v[k].as_str().unwrap_or("")).unwrap_or_default();
        let info = LoginInfo {
            user_id: v["user_id"].as_str().unwrap_or("").to_string(),
            salt: hx("salt"),
            wrapped_sign: hx("wrapped_sign"),
            uses_keyfile: v["uses_keyfile"].as_bool().unwrap_or(false),
            kdf: v["kdf"].as_str().unwrap_or("").to_string(),
        };
        let (signer, kek) = match &secret {
            Secret::Login(login) => signer_for(&info, login).map(|(s, k)| (s, Some(k)))?,
            Secret::Kek(kek) => (signer_with_kek(&info, kek)?, None),
        };
        r.user_id = info.user_id;
        r.signer = Some(signer.clone());
        r.otp_key = r.health_otp_key()?;
        r.otp = otp.code.trim().to_string();
        r.otp_ticket = otp.ticket.clone().filter(|t| !t.is_empty());
        r.login()?;
        Ok((r, signer, kek))
    }

    /// Verbindung für ein Konto mit seinem Signierschlüssel, ohne Kennwort (etwa wenn eine nur
    /// lesend geöffnete Cache-Kopie den Server wieder erreicht). Angemeldet wird bei der ersten
    /// Anfrage, bei einem Konto mit OTP über `ticket`.
    pub fn for_signer(target: ServerTarget, pinned: &str, user_id: &str, signer: SigningKey, ticket: Option<String>) -> HttpRemote {
        let mut r = HttpRemote::new(target, pinned);
        r.user_id = user_id.to_string();
        r.signer = Some(signer);
        r.otp_ticket = ticket;
        r
    }

    /// Ticket der letzten Anmeldung mit Code, neu vom Server oder mitgegeben; zum Speichern in
    /// `databases.json`.
    pub fn otp_ticket(&self) -> Option<String> {
        self.otp_ticket.clone()
    }

    /// Öffentlicher OTP-Schlüssel des Servers (aus `/api/health` bei `connect`).
    pub fn otp_key(&self) -> Option<Vec<u8>> {
        self.otp_key.clone()
    }

    /// Meldet noch einmal mit `code` an, etwa nachdem `otp_server` neu verpackt ist und der Server
    /// den Code jetzt selbst prüft: dafür gibt es ein Ticket. Scheitert es, bleibt die Sitzung.
    pub fn login_with_code(&mut self, code: &str) -> Result<(), Fault> {
        self.otp = code.trim().to_string();
        self.login()
    }

    /// Lädt eine Datenbankdatei als neue Datenbank auf den Server (Umzug, nur mit
    /// Einrichtungscode). `overwrite` ersetzt eine vorhandene gleichen Namens. Liefert die
    /// Revision, unter der sie jetzt am Server liegt.
    pub fn upload_new(target: &ServerTarget, pinned: &str, init_token: &str, file: &Path, overwrite: bool) -> Result<String, Fault> {
        let r = HttpRemote::new(target.clone(), pinned);
        let data = read_file(file)?;
        let revision = uuid::Uuid::new_v4().to_string();
        let mut h = vec![("X-Init-Token", init_token.trim()), ("X-Revision", revision.as_str())];
        if overwrite {
            h.push(("X-Overwrite", "1"));
        }
        r.client.send_file("PUT", &r.target.api("create"), &h, Some(&data)).map_err(|f| r.fault(f))?;
        Ok(revision)
    }

    /// Anmeldung mit Signatur über eine frische Challenge, dazu OTP-Code oder Ticket; setzt das
    /// Sitzungs-Token. Der Code gilt nur einmal, danach meldet das Ticket an.
    fn login(&mut self) -> Result<(), Fault> {
        let not_logged_in = || t("Nicht angemeldet.", "Not logged in.").to_string();
        let signer = self.signer.as_ref().ok_or_else(not_logged_in)?;
        let v = self.get_json(&format!("{}?user_id={}", self.target.api("challenge"), url_encode(&self.user_id)))?;
        let nonce = v["nonce"].as_str().unwrap_or("").to_string();
        let sig = crypto::sign(signer, auth_msg(&self.target.db, &nonce).as_bytes());
        let otp = std::mem::take(&mut self.otp);
        let body = serde_json::json!({ "user_id": self.user_id, "nonce": nonce, "sig": to_hex(&sig), "otp": otp, "otp_ticket": self.otp_ticket }).to_string();
        let v = self
            .client
            .send("POST", &self.target.api("session"), &[("Content-Type", "application/json")], Some(body.as_bytes()))
            .map_err(|f| self.fault(f))?
            .json()?;
        self.token = Some(v["token"].as_str().ok_or_else(not_logged_in)?.to_string());
        if let Some(ticket) = v["otp_ticket"].as_str().filter(|t| !t.is_empty()) {
            self.otp_ticket = Some(ticket.to_string());
        }
        Ok(())
    }

    /// Neuanmeldung während des Betriebs: ohne Code, nur mit Ticket. Verlangt der Server den Code,
    /// ist das Ticket abgelaufen (`otp_expired_text`).
    fn relogin(&mut self) -> Result<(), Fault> {
        self.login().map_err(|err| if err.kind == Kind::NeedOtp { Fault::from(otp_expired_text()).fatal(true) } else { err })
    }

    /// Angemeldete Anfrage; ist die Sitzung abgelaufen (Server neu gestartet, 12 Stunden um),
    /// wird einmal neu angemeldet. `file`: Datei holen oder hochladen (längeres Zeitlimit).
    fn call(&mut self, method: &str, action: &str, headers: &[(&str, &str)], body: Option<&[u8]>, file: bool) -> Result<Resp, Fault> {
        let url = self.target.api(action);
        for attempt in 0..2 {
            if self.token.is_none() {
                self.relogin()?;
            }
            let auth = format!("Bearer {}", self.token.as_deref().unwrap_or(""));
            let mut h: Vec<(&str, &str)> = vec![("Authorization", auth.as_str())];
            h.extend_from_slice(headers);
            let res = if file { self.client.send_file(method, &url, &h, body) } else { self.client.send(method, &url, &h, body) };
            match res {
                Ok(r) => return Ok(r),
                Err(Fail::Status(401, _)) if attempt == 0 && self.signer.is_some() => self.token = None,
                Err(f) => return Err(self.fault(f)),
            }
        }
        Err(t("Nicht angemeldet.", "Not logged in.").into())
    }

    /// Gibt es die Datenbank auf dem Server? Ein klares Nein nur, wenn die Antwort `exists`
    /// enthält (so antwortet nur ein Remoteject-Server, kein Reverse-Proxy davor).
    pub fn exists(&self) -> Result<bool, Fault> {
        self.get_json(&self.target.api("exists"))?["exists"].as_bool().ok_or_else(|| t("Unerwartete Antwort des Servers.", "Unexpected response from the server.").into())
    }

    /// Aktuelle Revision am Server.
    pub fn revision(&mut self) -> Result<String, Fault> {
        let v = self.call("GET", "revision", &[], None, false)?.json()?;
        Ok(v["revision"].as_str().unwrap_or("").to_string())
    }

    /// Letzte Anmeldung je Konto-ID (Unix-Sekunden), nur für Administratoren. `None`: der Server ist
    /// älter und kennt die Abfrage nicht.
    pub fn last_logins(&mut self) -> Result<Option<LastLogins>, Fault> {
        self.logins_from("logins")
    }

    fn logins_from(&mut self, action: &str) -> Result<Option<LastLogins>, Fault> {
        match self.call("GET", action, &[], None, false) {
            Ok(r) => Ok(Some(serde_json::from_value(r.json()?["logins"].take()).map_err(|e| e.to_string())?)),
            Err(f) if f.kind == Kind::NotFound => Ok(None),
            Err(f) => Err(f),
        }
    }

    /// Frühere Fassungen am Server, neueste zuerst, nur für Administratoren. `None`: der Server ist
    /// älter und kennt die Abfrage nicht.
    pub fn versions(&mut self) -> Result<Option<Vec<OldVersion>>, Fault> {
        match self.call("GET", "versions", &[], None, false) {
            Ok(r) => Ok(Some(serde_json::from_value(r.json()?["versions"].take()).map_err(|e| e.to_string())?)),
            Err(f) if f.kind == Kind::NotFound => Ok(None),
            Err(f) => Err(f),
        }
    }

    /// Holt eine Fassung aus `versions` nach `local`.
    pub fn download_version(&mut self, id: &str, local: &Path) -> Result<(), Fault> {
        let r = self.call("GET", &format!("versions/{id}"), &[], None, true)?;
        std::fs::write(local, &r.body).map_err(|err| format!("{} {}: {err}", t("Datei nicht schreibbar:", "File not writable:"), local.display()).into())
    }

    /// Update des Programms vom Server: leerer Name = seine Antwort dazu (`{"update": ...}`), sonst eine der
    /// Dateien (`remoteject_server::client`). `None`: der Server ist älter und liefert keine aus.
    pub fn client_file(&mut self, name: &str) -> Result<Option<Vec<u8>>, Fault> {
        let action = if name.is_empty() { "client".to_string() } else { format!("client/{name}") };
        match self.call("GET", &action, &[], None, !name.is_empty()) {
            Ok(r) => Ok(Some(r.body)),
            Err(f) if f.kind == Kind::NotFound => Ok(None),
            Err(f) => Err(f),
        }
    }

    /// Mehr Zeit für große Dateien über eine langsame Leitung, nur für Verbindungen im Hintergrund.
    pub fn patient(mut self) -> HttpRemote {
        self.client = Client::with_limits(&self.pinned, crate::update::LIMITS);
        self
    }

    /// Holt die Datei nach `local` und gibt ihre Revision zurück.
    pub fn download(&mut self, local: &Path) -> Result<String, Fault> {
        let r = self.call("GET", "file", &[], None, true)?;
        let rev = r.header("X-Revision").unwrap_or("").to_string();
        std::fs::write(local, &r.body).map_err(|err| format!("{} {}: {err}", t("Datei nicht schreibbar:", "File not writable:"), local.display()))?;
        Ok(rev)
    }

    /// Lädt `local` als neue Revision `rev` hoch. Braucht die eigene Sperre. `base` ist die
    /// Revision, auf der die lokale Änderung aufbaut (die zuletzt geholte oder hochgeladene); ist
    /// die Datei am Server inzwischen eine andere, lehnt der Server ab (409).
    pub fn upload(&mut self, local: &Path, rev: &str, base: &str) -> Result<(), Fault> {
        let data = read_file(local)?;
        self.call("PUT", "file", &[("X-Revision", rev), ("X-Base-Revision", base)], Some(&data), true)?;
        Ok(())
    }

    /// Sperrt die Datenbank für einen Speichervorgang. `Some(holder)`, wenn sie gerade jemand
    /// anderes hält. Hat dieses Konto zuletzt eine Sperre ablaufen lassen, gleich `Kind::Barred`
    /// (Warten hilft dann nicht).
    pub fn try_lock(&mut self) -> Result<Option<String>, Fault> {
        match self.call("POST", "lock", &[], None, false) {
            Ok(_) => Ok(None),
            Err(Fault { kind: Kind::Held(holder), .. }) => Ok(Some(holder)),
            Err(f) => Err(f),
        }
    }

    /// Gibt die eigene Sperre frei; Fehler zählen nicht (die Sperre läuft am Server ab).
    pub fn unlock(&mut self) -> Result<(), Fault> {
        if self.token.is_some() {
            let _ = self.call("DELETE", "lock", &[], None, false);
        }
        Ok(())
    }

    /// Wie `unlock`, aber mit Ergebnis (Nachholen nach einem Netzfehler).
    pub fn try_unlock(&mut self) -> Result<(), Fault> {
        self.call("DELETE", "lock", &[], None, false).map(|_| ())
    }

    /// Vergisst offene Verbindungen: nach einem Netzfehler kann eine tot sein, ohne dass es jemand
    /// merkt (VPN weg), und in Tests lässt der Server im selben Prozess sie nach `stop` offen. Eine
    /// Anfrage darüber hinge bis zum Zeitlimit (`Limits`).
    pub fn forget_connections(&mut self) {
        self.client = Client::new(&self.pinned);
    }

    /// Neuer Signierschlüssel des Kontos (etwa nach einem Kennwortwechsel), für die nächste
    /// Neuanmeldung.
    pub fn set_signer(&mut self, signer: SigningKey) {
        self.signer = Some(signer);
    }

    /// OTP-Ticket für die nächste Neuanmeldung (etwa nach dem Einrichten von OTP).
    pub fn set_otp_ticket(&mut self, ticket: Option<String>) {
        self.otp_ticket = ticket.filter(|t| !t.is_empty());
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::dbfile::crypto::{KdfParams, SecretKey};
    use crate::dbfile::file::{DbFile, Login};
    use crate::dbfile::local::LocalState;
    use crate::dbfile::store::FileStore;
    use crate::model::*;
    use crate::store::{FileOps, Store};
    use std::path::{Path, PathBuf};

    const INIT: &str = "einrichtung-test";
    const PW: &str = "pw-admin-1";

    fn test_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("rdpm-client-tests").join(format!("{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Server im selben Prozess mit selbst signiertem Zertifikat; hält an und räumt auf, wenn er
    /// verworfen wird.
    struct Srv {
        handle: Option<remoteject_server::Handle>,
        dir: PathBuf,
        target: ServerTarget,
        fp: String,
    }

    impl Drop for Srv {
        fn drop(&mut self) {
            if let Some(h) = self.handle.take() {
                h.stop();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn server_on(dir: &Path, listen: &str) -> remoteject_server::Handle {
        // Die Tests vergleichen seine deutschen Texte, die öffentliche Fassung beginnt mit Englisch
        remoteject_server::i18n::set_english(false);
        remoteject_server::start(remoteject_server::Config {
            data_dir: dir.join("srv"),
            listen: listen.into(),
            tls: remoteject_server::Tls::Auto,
            init_token: INIT.into(),
            keep_versions: 5,
            per_ip: remoteject_server::DEFAULT_PER_IP,
            hostname: "rdpm".into(),
            trusted_proxy: vec![],
            client_dir: None,
        })
        .expect("Server starten")
    }

    fn start(name: &str) -> Srv {
        let dir = test_dir(name);
        let handle = server_on(&dir, "127.0.0.1:0");
        let target = ServerTarget::parse(&format!("https://127.0.0.1:{}/db/team", handle.addr.port())).unwrap();
        let fp = handle.fingerprint.clone().expect("Fingerabdruck");
        Srv { handle: Some(handle), dir, target, fp }
    }

    fn login(pw: &str) -> Login {
        Login { password: pw.into(), keyfile: None, ..Default::default() }
    }

    /// Legt die Datenbank `team` an und lädt sie mit dem Einrichtungscode hoch; liefert den
    /// Kontoschlüssel von `admin`.
    fn new_db(s: &Srv) -> SecretKey {
        let p = s.dir.join("neu.rdpdb");
        let (f, kek) = DbFile::create_kek(&p, "Team", "admin", "Admin", &login(PW), KdfParams::minimum()).unwrap();
        drop(f);
        HttpRemote::upload_new(&s.target, &s.fp, INIT, &p, false).unwrap();
        kek
    }

    fn connect(s: &Srv) -> HttpRemote {
        HttpRemote::connect(s.target.clone(), &s.fp, "admin", Secret::Login(login(PW)), &OtpInput::default()).unwrap().0
    }

    /// Neue Verbindung in der Datei, wie das Programm sie speichert (mit Protokolleintrag).
    fn add_connection(p: &Path, kek: &SecretKey, name: &str) {
        let s = FileStore::new(DbFile::open_with_kek(p, "admin", kek).unwrap(), LocalState::open_memory());
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = name.into();
        s.save_connection(&c).unwrap();
    }

    fn server_log(s: &Srv) -> String {
        std::fs::read_to_string(s.dir.join("srv").join("server.log")).unwrap_or_default()
    }

    /// Port, mit dem die Verbindung aufgebaut wird (derselbe URL-Parser wie beim Senden).
    fn port_of(t: &ServerTarget) -> Option<u16> {
        ureq::get(&t.api("health")).request_url().unwrap().as_url().port_or_known_default()
    }

    #[test]
    fn target_parse_defaults() {
        let t = ServerTarget::parse("srv/db/team").unwrap();
        assert_eq!((t.base.as_str(), t.db.as_str()), ("https://srv", "team"));
        assert_eq!(t.url(), "https://srv/db/team");
        assert_eq!(t.host_id(), "https://srv");
        assert_eq!(ServerTarget::parse(&t.url()).unwrap(), t);
        assert_eq!(ServerTarget::parse(" srv:9000/db/x ").unwrap().base, "https://srv:9000");
        assert_eq!(ServerTarget::parse("[::1]/db/x").unwrap().base, "https://[::1]");
        let t = ServerTarget::parse("http://srv:9/db/x").unwrap();
        assert_eq!((t.base.as_str(), t.db.as_str()), ("http://srv:9", "x"));
        // Nie ein Port von selbst: ohne Angabe der des Schemas, ohne Schema https, also 443 (etwa
        // hinter einem Reverse-Proxy); den Standardport des Servers nur, wenn er dasteht
        for (addr, port) in [("remoteject.firma.local", 443), ("https://remoteject.firma.local", 443), ("remoteject.firma.local:8444", 8444), ("https://remoteject.firma.local:8444", 8444), ("http://remoteject.firma.local", 80)] {
            let t = ServerTarget::parse(&format!("{addr}/db/x")).unwrap();
            assert_eq!(port_of(&t), Some(port), "{addr}");
        }
        assert_eq!(ServerTarget::parse("remoteject.firma.local/db/x").unwrap().base, "https://remoteject.firma.local");
        assert_eq!(ServerTarget::parse("remoteject.firma.local:8444/db/x").unwrap().base, "https://remoteject.firma.local:8444");
        assert!(ServerTarget::parse(&format!("srv/db/{}", "a".repeat(64))).is_ok());
        let long = format!("srv/db/{}", "a".repeat(65));
        for bad in ["srv/db/a b", "srv/db/", "srv", "/db/x", "srv/db/ä", "srv/db/x/y", "ftp://srv/db/x", "https:///db/x", long.as_str()] {
            assert!(ServerTarget::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unknown_certificate_reports_fingerprint() {
        let s = start("unbekannt");
        let err = HttpRemote::probe(&s.target, "").unwrap_err();
        assert_eq!(err, Kind::UnknownCert(s.fp.clone()));
        let text = cert_refusal_text(&err);
        assert!(text.contains(&s.fp), "{text}");
        HttpRemote::probe(&s.target, &s.fp).unwrap();
    }

    /// Review Focus 3: Server neu aufgesetzt, anderes Zertifikat. Klare Warnung, keine Anmeldung,
    /// kein stilles Neu-Pinnen.
    #[test]
    fn changed_certificate_is_refused() {
        let s = start("geaendert");
        new_db(&s);
        let old = format!("SHA256:{}", ["AB"; 32].join(":"));
        let err = HttpRemote::probe(&s.target, &old).unwrap_err();
        assert_eq!(err, Kind::ChangedCert);
        assert_eq!(cert_refusal_text(&err), err.text);
        assert!(err.contains(&old) && err.contains(&s.fp), "nennt beide Fingerabdrücke: {err}");
        let err = HttpRemote::connect(s.target.clone(), &old, "admin", Secret::Login(login(PW)), &OtpInput::default()).err().unwrap();
        assert!(err.contains(&old) && err.contains(&s.fp), "{err}");
        assert!(!server_log(&s).contains("angemeldet"), "keine Anfrage kam an: {}", server_log(&s));
        // Gegenprobe: mit dem richtigen Fingerabdruck geht die Anmeldung, und sie steht im Log
        connect(&s);
        assert!(server_log(&s).contains("admin angemeldet"));
    }

    /// Ein älterer Server kennt die Abfrage nicht (404): kein Fehler, nur keine Zeiten.
    #[test]
    fn last_logins_optional_on_old_servers() {
        let s = start("anmeldungen-alt");
        new_db(&s);
        let mut r = connect(&s);
        assert_eq!(r.last_logins().unwrap().unwrap().len(), 1);
        assert_eq!(r.logins_from("gibt-es-nicht"), Ok(None));
    }

    #[test]
    fn upload_new_needs_init_token() {
        let s = start("einrichtung");
        let p = s.dir.join("neu.rdpdb");
        drop(DbFile::create(&p, "Team", "admin", "Admin", &login(PW), KdfParams::minimum()).unwrap());
        let err = HttpRemote::connect(s.target.clone(), &s.fp, "admin", Secret::Login(login(PW)), &OtpInput::default()).err().unwrap();
        assert!(err.contains("gibt es auf dem Server nicht"), "{err}");
        let err = HttpRemote::upload_new(&s.target, &s.fp, "falsch", &p, false).unwrap_err();
        assert!(err.contains("Einrichtungscode"), "{err}");
        HttpRemote::upload_new(&s.target, &s.fp, INIT, &p, false).unwrap();
        assert!(connect(&s).exists().unwrap());
        let err = HttpRemote::upload_new(&s.target, &s.fp, INIT, &p, false).unwrap_err();
        assert!(err.contains("schon"), "kein Überschreiben ohne Rückfrage: {err}");
        HttpRemote::upload_new(&s.target, &s.fp, INIT, &p, true).unwrap();
    }

    #[test]
    fn login_with_password_and_with_kek() {
        let s = start("anmeldung");
        let kek = new_db(&s);
        let (mut r1, s1, k1) = HttpRemote::connect(s.target.clone(), &s.fp, "ADMIN", Secret::Login(login(PW)), &OtpInput::default()).unwrap();
        assert_eq!(k1.expect("Kontoschlüssel zum Merken").0, kek.0);
        let (mut r2, s2, k2) = HttpRemote::connect(s.target.clone(), &s.fp, "admin", Secret::Kek(kek.clone()), &OtpInput::default()).unwrap();
        assert!(k2.is_none());
        assert_eq!(s1.verifying_key(), s2.verifying_key());
        // Beide Sitzungen gelten: der Server hat die Signatur über `rdpm-auth|{db}|{nonce}` angenommen
        assert_eq!(r1.revision().unwrap(), r2.revision().unwrap());
        assert_eq!(auth_msg("team", "n1"), "rdpm-auth|team|n1");
        // OTP-Schlüssel des Servers wie in `/api/health`; ohne OTP am Konto kein Ticket
        let key = r1.otp_key().expect("otp_key");
        assert_eq!(key.len(), 32);
        assert_eq!(HttpRemote::otp_key_of(&s.target, &s.fp).unwrap(), Some(key));
        assert_eq!(r1.otp_ticket(), None);
        // Falsches Kennwort und unbekanntes Konto melden dasselbe (Schlüsseldatei dabei, weil der
        // Server für erfundene Namen manchmal eine verlangt)
        let kf = Some(vec![7u8; 32]);
        let wrong = Login { password: "falsch".into(), keyfile: kf.clone(), ..Default::default() };
        assert_eq!(HttpRemote::connect(s.target.clone(), &s.fp, "admin", Secret::Login(wrong), &OtpInput::default()).err().unwrap(), Kind::BadLogin);
        let nobody = Login { password: PW.into(), keyfile: kf, ..Default::default() };
        assert_eq!(HttpRemote::connect(s.target.clone(), &s.fp, "niemand", Secret::Login(nobody), &OtpInput::default()).err().unwrap(), Kind::BadLogin);
        assert_eq!(HttpRemote::connect(s.target.clone(), &s.fp, "admin", Secret::Kek(SecretKey::random()), &OtpInput::default()).err().unwrap(), Kind::BadLogin);
    }

    #[test]
    fn download_lock_upload_roundtrip() {
        let s = start("abgleich");
        let kek = new_db(&s);
        let mut a = connect(&s);
        let local = s.dir.join("a.rdpdb");
        let rev0 = a.download(&local).unwrap();
        assert!(!rev0.is_empty());
        assert_eq!(a.try_lock().unwrap(), None);
        assert_eq!(a.revision().unwrap(), rev0);
        add_connection(&local, &kek, "Eins");
        a.upload(&local, "rev-1", &rev0).unwrap();
        assert_eq!(a.revision().unwrap(), "rev-1");
        a.unlock().unwrap();
        // Ohne Sperre kein Hochladen
        add_connection(&local, &kek, "Zwei");
        assert!(a.upload(&local, "rev-2", "rev-1").unwrap_err().contains("Sperre"));
        assert_eq!(a.revision().unwrap(), "rev-1");
        // Veraltete Ausgangsfassung: ein zweiter PC desselben Kontos lädt dazwischen hoch
        assert_eq!(a.try_lock().unwrap(), None);
        let mut b = connect(&s);
        let other = s.dir.join("b.rdpdb");
        assert_eq!(b.download(&other).unwrap(), "rev-1");
        assert_eq!(b.try_lock().unwrap(), None, "dieselbe Sperre, dasselbe Konto");
        add_connection(&other, &kek, "Von B");
        b.upload(&other, "rev-b", "rev-1").unwrap();
        let err = a.upload(&local, "rev-3", "rev-1").unwrap_err();
        assert!(err.contains("inzwischen geändert"), "{err}");
        assert_eq!(a.revision().unwrap(), "rev-b");
        let fresh = s.dir.join("c.rdpdb");
        assert_eq!(a.download(&fresh).unwrap(), "rev-b");
        a.unlock().unwrap();
        b.unlock().unwrap();
    }

    #[test]
    fn server_rejects_upload_without_audit() {
        let s = start("ohne-protokoll");
        new_db(&s);
        let mut a = connect(&s);
        let local = s.dir.join("a.rdpdb");
        let rev = a.download(&local).unwrap();
        rusqlite::Connection::open(&local).unwrap().execute("UPDATE folders SET sort = sort + 1", []).unwrap();
        assert_eq!(a.try_lock().unwrap(), None);
        let err = a.upload(&local, "rev-x", &rev).unwrap_err();
        assert!(err.contains("Protokolleintrag"), "Text des Servers: {err}");
        assert_eq!(a.revision().unwrap(), rev);
        a.unlock().unwrap();
    }

    /// Sitzungen liegen beim Server nur im Speicher: nach einem Neustart meldet sich der Client
    /// bei der nächsten Anfrage einmal von selbst neu an. Dazwischen: keine Verbindung, und das
    /// schnell (Verbindungsaufbau, nicht das Zeitlimit der ganzen Anfrage).
    #[test]
    fn relogin_after_server_restart() {
        let mut s = start("neustart");
        new_db(&s);
        let mut a = connect(&s);
        let rev = a.revision().unwrap();
        let port = s.handle.as_ref().unwrap().addr.port();
        s.handle.take().unwrap().stop();
        a.forget_connections();
        let t0 = std::time::Instant::now();
        let err = a.revision().unwrap_err();
        assert!(err.kind == Kind::Offline, "{err}");
        assert!(t0.elapsed() < std::time::Duration::from_secs(10), "{:?}", t0.elapsed());
        s.handle = Some(server_on(&s.dir, &format!("127.0.0.1:{port}")));
        assert_eq!(a.revision().unwrap(), rev);
        assert_eq!(server_log(&s).matches("admin angemeldet").count(), 2);
    }

    /// Ein abgelehntes Zertifikat gilt nur für die Anfrage, bei der es kam: ist der Server danach
    /// weg, heißt der nächste Fehler "keine Verbindung", nicht wieder Zertifikatswarnung.
    #[test]
    fn rejected_certificate_is_forgotten_per_request() {
        let mut s = start("zertifikat-dann-weg");
        let old = format!("SHA256:{}", ["AB"; 32].join(":"));
        let r = HttpRemote::new(s.target.clone(), &old);
        let health = format!("{}/api/health", s.target.base);
        let err = r.get_json(&health).unwrap_err();
        assert!(err.contains(&s.fp) && err.kind != Kind::Offline, "{err}");
        s.handle.take().unwrap().stop();
        let err = r.get_json(&health).unwrap_err();
        assert!(err.kind == Kind::Offline, "{err}");
    }

    /// Antwortet auf jede Verbindung mit `status` (wie ein Reverse-Proxy vor einem gestoppten
    /// Server). Liefert die Adresse.
    fn answering(status: &'static str) -> String {
        answering_with(status, "proxy")
    }

    /// Antwortet auf jede Verbindung mit `status` und `body` (auch für die Tests von `remote`).
    /// Liefert die Adresse.
    pub(in crate::server) fn answering_with(status: &'static str, body: &'static str) -> String {
        answering_typed(status, "", body)
    }

    /// Wie `answering_with`, dazu mit dem Content-Type `ctype` (leer: ohne).
    pub(in crate::server) fn answering_typed(status: &'static str, ctype: &'static str, body: &'static str) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let ctype = if ctype.is_empty() { String::new() } else { format!("Content-Type: {ctype}\r\n") };
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                use std::io::{Read, Write};
                let mut buf = [0u8; 4096];
                let _ = c.read(&mut buf);
                let _ = c.write_all(format!("HTTP/1.1 {status}\r\n{ctype}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        format!("http://{addr}/db/team")
    }

    /// Ein klares Nein zu `exists` nur mit dem Feld `exists`. Eine 404 eines Reverse-Proxys
    /// (ohne `{"error": ...}`) heißt: Server nicht erreichbar, nicht "gibt es nicht".
    #[test]
    fn exists_needs_a_clear_answer() {
        let r = HttpRemote::new(ServerTarget::parse(&answering_with("404 Not Found", "404 page not found")).unwrap(), "");
        let err = r.exists().unwrap_err();
        assert!(err.kind == Kind::Offline && !err.contains("page not found"), "{err}");
        assert_eq!(err, Kind::Offline);
        let r = HttpRemote::new(ServerTarget::parse(&answering_with("404 Not Found", r#"{"error":"Die Datenbank gibt es nicht."}"#)).unwrap(), "");
        assert_eq!(r.exists().unwrap_err(), Kind::NotFound);
        let r = HttpRemote::new(ServerTarget::parse(&answering_with("200 OK", "{}")).unwrap(), "");
        assert_eq!(r.exists().unwrap_err(), Kind::Other);
        let r = HttpRemote::new(ServerTarget::parse(&answering_with("200 OK", r#"{"exists":false}"#)).unwrap(), "");
        assert_eq!(r.exists(), Ok(false));
    }

    /// Sperrverbot nach einer abgelaufenen Sperre (`{"barred": true}`): sofort die eigene
    /// Meldung, ohne die Wartezeit auf einen Inhaber.
    #[test]
    fn barred_lock_reports_at_once() {
        let t = ServerTarget::parse(&answering_with("423 Locked", r#"{"barred":true}"#)).unwrap();
        let mut r = HttpRemote::new(t, "");
        r.token = Some("x".into());
        let t0 = std::time::Instant::now();
        let err = super::super::remote::acquire(&mut r).unwrap_err();
        assert!(err == Kind::Barred && !err.fatal);
        assert!(t0.elapsed() < std::time::Duration::from_secs(3), "gewartet: {:?}", t0.elapsed());
    }

    /// Nimmt Verbindungen an und antwortet nie. Liefert die Adresse.
    fn silent() -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut held = vec![];
            for c in l.incoming().flatten() {
                held.push(c);
            }
        });
        format!("http://{addr}/db/team")
    }

    /// Ein Server, der die Verbindung annimmt und nie antwortet, hält höchstens bis zum
    /// Zeitlimit auf: kleine Anfragen `api`, die Datei `file`. Ohne `forget_connections`.
    #[test]
    fn silent_server_fails_within_limits() {
        assert_eq!(super::super::http::LIMITS.connect, std::time::Duration::from_secs(5));
        assert_eq!(super::super::http::LIMITS.api, std::time::Duration::from_secs(15));
        assert_eq!(super::super::http::LIMITS.file, std::time::Duration::from_secs(60));
        let sec = std::time::Duration::from_secs;
        super::super::http::set_test_limits(super::super::http::Limits { connect: sec(1), api: sec(1), file: sec(2) });
        let t = ServerTarget::parse(&silent()).unwrap();
        let t0 = std::time::Instant::now();
        let err = HttpRemote::probe(&t, "").unwrap_err();
        assert!(err.kind == Kind::Offline, "{err}");
        assert!(t0.elapsed() < sec(4), "{:?}", t0.elapsed());
        // Schreiben: Hochladen der Datei mit einem (erfundenen) Sitzungs-Token
        let mut r = HttpRemote::new(t, "");
        r.token = Some("x".into());
        let p = std::env::temp_dir().join(format!("rdpm-stumm-{}.bin", uuid::Uuid::new_v4()));
        std::fs::write(&p, b"inhalt").unwrap();
        let t0 = std::time::Instant::now();
        let err = r.upload(&p, "rev", "").unwrap_err();
        assert!(err.kind == Kind::Offline, "{err}");
        let took = t0.elapsed();
        assert!(took >= sec(2) && took < sec(5), "Zeitlimit der Datei: {took:?}");
        let _ = std::fs::remove_file(&p);
    }

    /// 502, 503 und 504 kommen von einem Reverse-Proxy, dessen Server dahinter fehlt: offline.
    #[test]
    fn gateway_errors_count_as_offline() {
        for status in ["502 Bad Gateway", "503 Service Unavailable", "504 Gateway Timeout"] {
            let t = ServerTarget::parse(&answering(status)).unwrap();
            let err = HttpRemote::probe(&t, "").unwrap_err();
            assert!(err.kind == Kind::Offline, "{status}: {err}");
        }
        // Ein Fehler des eigenen Servers (immer mit {"error": ...}) bleibt ein Fehler
        let t = ServerTarget::parse(&answering_with("500 Internal Server Error", r#"{"error":"kaputt"}"#)).unwrap();
        assert_eq!(HttpRemote::probe(&t, "").unwrap_err(), "kaputt");
        // Ohne dieses Format kommt die Antwort von etwas anderem: nicht erreichbar
        let t = ServerTarget::parse(&answering("500 Internal Server Error")).unwrap();
        assert!(HttpRemote::probe(&t, "").unwrap_err().kind == Kind::Offline);
    }

    /// Ohne VPN antwortet unter dem Namen der Webserver des Hosters: seine Seiten (404 als HTML,
    /// eine Startseite, fremdes JSON) heißen "Server nicht erreichbar", und HTML kommt nie in die
    /// Meldung. Auch bei der Anmeldung, damit eine Cache-Kopie nur lesend öffnet.
    #[test]
    fn foreign_answers_count_as_offline() {
        const PAGE: &str = "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01//EN\">\n<html><head><title>404 Not Found</title></head><body><h1>Not Found</h1></body></html>";
        let hoster = ServerTarget::parse(&answering_typed("404 Not Found", "text/html; charset=iso-8859-1", PAGE)).unwrap();
        let err = HttpRemote::probe(&hoster, "").unwrap_err();
        assert!(err.kind == Kind::Offline && err.contains("HTTP 404") && !err.contains('<'), "{err}");
        let err = HttpRemote::connect(hoster, "", "admin", Secret::Login(login(PW)), &OtpInput::default()).err().unwrap();
        assert!(err.kind == Kind::Offline && !err.contains('<'), "{err}");
        let start_page = ServerTarget::parse(&answering_typed("200 OK", "text/html", "<html><body>Willkommen</body></html>")).unwrap();
        let err = HttpRemote::probe(&start_page, "").unwrap_err();
        assert!(err.kind == Kind::Offline && !err.contains('<'), "{err}");
        let other_json = ServerTarget::parse(&answering_typed("200 OK", "application/json", r#"{"ok":true}"#)).unwrap();
        assert!(HttpRemote::probe(&other_json, "").unwrap_err().kind == Kind::Offline);
    }

    /// Die Ausgangsfassung eines Uploads ist die Fassung, auf der die lokale Änderung aufbaut,
    /// nicht die beim Sperren: eine Änderung eines anderen PCs, die nach dem Holen und vor dem
    /// Sperren hochgeladen wurde, lässt der Server so nicht überschreiben.
    #[test]
    fn base_revision_comes_from_download_not_lock() {
        let s = start("ausgangsfassung");
        let kek = new_db(&s);
        let mut a = connect(&s);
        let local = s.dir.join("a.rdpdb");
        let base = a.download(&local).unwrap();
        let mut b = connect(&s);
        let other = s.dir.join("b.rdpdb");
        let rev_b = b.download(&other).unwrap();
        assert_eq!(b.try_lock().unwrap(), None);
        add_connection(&other, &kek, "Von B");
        b.upload(&other, "rev-b", &rev_b).unwrap();
        b.unlock().unwrap();
        assert_eq!(a.try_lock().unwrap(), None);
        add_connection(&local, &kek, "Von A");
        let err = a.upload(&local, "rev-a", &base).unwrap_err();
        assert!(err.contains("inzwischen geändert"), "{err}");
        assert_eq!(a.revision().unwrap(), "rev-b");
        a.unlock().unwrap();
    }

    /// Endgültig sind Zertifikat, abgelehnte Anmeldung und gesperrtes Konto; 500, 429 und
    /// Ähnliches nicht.
    #[test]
    fn fatal_errors_are_classified() {
        let mut s = start("einstufung");
        new_db(&s);
        let old = format!("SHA256:{}", ["AB"; 32].join(":"));
        let r = HttpRemote::new(s.target.clone(), &old);
        let health = format!("{}/api/health", s.target.base);
        assert!(r.get_json(&health).unwrap_err().fatal, "Zertifikat geändert");
        let r = HttpRemote::new(s.target.clone(), "");
        assert!(r.get_json(&health).unwrap_err().fatal, "Zertifikat unbekannt");
        let mut r = HttpRemote::for_signer(s.target.clone(), &s.fp, "keine-id", crypto::new_signing_key(), None);
        assert!(r.revision().unwrap_err().fatal, "Anmeldung abgelehnt");
        let mut ok = connect(&s);
        ok.revision().unwrap();
        s.handle.take().unwrap().stop();
        let t5 = ServerTarget::parse(&answering("500 Internal Server Error")).unwrap();
        let r = HttpRemote::new(t5.clone(), "");
        assert!(r.get_json(&format!("{}/api/health", t5.base)).is_err_and(|f| !f.fatal), "500");
        let t4 = ServerTarget::parse(&answering("429 Too Many Requests")).unwrap();
        let r = HttpRemote::new(t4.clone(), "");
        assert!(r.get_json(&format!("{}/api/health", t4.base)).is_err_and(|f| !f.fatal), "429");
    }

    #[test]
    fn otp_texts() {
        // Nach `Poll::Lost` ist die Datenbank zu: neu öffnen, nicht sperren
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let de = otp_expired_text();
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let en = otp_expired_text();
        crate::i18n::set_lang(crate::i18n::Lang::De);
        assert_eq!(de, "Die OTP-Bestätigung ist abgelaufen. Bitte die Datenbank neu öffnen und den OTP-Code eingeben.");
        assert_eq!(en, "The OTP confirmation has expired. Please open the database again and enter the OTP code.");
    }

    #[test]
    fn connection_moves_between_threads() {
        // Anmelden und Abfragen laufen im Hintergrund-Thread
        fn send<T: Send>() {}
        send::<HttpRemote>();
    }

    /// Jede schreibende Methode von `Store` erzeugt eine Fassung, die der Server annimmt: dieselben
    /// Formeln (Schema, Protokoll-Hash, Schlüsselkette) auf beiden Seiten.
    #[test]
    fn formulas_match_server() {
        use remoteject_server::verify::{unchanged, verify_full, verify_upload, Db};
        let dir = test_dir("formeln");
        let p = dir.join("team.rdpdb");
        let f = DbFile::create(&p, "Team", "admin", "Admin", &login(PW), KdfParams::minimum()).unwrap();
        let uid = f.me().id.clone();
        let s = FileStore::new(f, LocalState::open_memory());
        let snap = |s: &FileStore| {
            let q = dir.join(format!("{}.rdpdb", uuid::Uuid::new_v4()));
            FileOps::vacuum_into(s, &q).unwrap();
            Db::open(&q).unwrap()
        };
        let folder = Folder::new(ROOT_FOLDER, "Kunden");
        let mut conn = Connection::new(&folder.id, Protocol::Rdp);
        conn.name = "DC01".into();
        let mut gone = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        gone.name = "Alt".into();
        gone.deleted = true;
        let cred = Credential::new(Protocol::Rdp, false);
        let profile = SettingProfile::new(Protocol::Rdp, false);
        let app = ExtApp { name: "Ping".into(), path: "ping.exe".into(), ..Default::default() };
        let keyseq = KeySequence { id: "K1".into(), name: "Strg+Alt+Entf".into(), ..Default::default() };
        let icon = IconRow { id: "I1".into(), png: vec![1, 2, 3], system: false, name: "Server".into() };
        type Op<'a> = Box<dyn Fn(&FileStore) + 'a>;
        let ops: Vec<(&str, Op)> = vec![
            ("set_config_blob", Box::new(|s| s.set_config_blob(Protocol::Rdp, br#"{"Test":1}"#.to_vec()).unwrap())),
            ("set_setting", Box::new(|s| s.set_setting(crate::dbreg::NAME_KEY, "Neu"))),
            ("rename", Box::new(|s| FileOps::rename(s, "Neuer").unwrap())),
            ("set_db_settings", Box::new(|s| FileOps::set_db_settings(s, &[(crate::dbreg::POLICY_REVEAL_KEY, "0".into())]).unwrap())),
            ("save_folder", Box::new(|s| s.save_folder(&folder).unwrap())),
            ("save_connection", Box::new(|s| s.save_connection(&conn).unwrap())),
            ("save_credential", Box::new(|s| s.save_credential(&cred).unwrap())),
            ("save_setting_profile", Box::new(|s| s.save_setting_profile(&profile).unwrap())),
            ("save_app", Box::new(|s| assert!(s.save_app(&app).unwrap() > 0))),
            ("save_keyseq", Box::new(|s| s.save_keyseq(&keyseq).unwrap())),
            ("save_icon", Box::new(|s| s.save_icon(&icon).unwrap())),
            ("delete_icon", Box::new(|s| s.delete_icon("I1").unwrap())),
            ("delete_keyseq", Box::new(|s| s.delete_keyseq("K1").unwrap())),
            ("delete_app", Box::new(|s| s.delete_app(s.load_apps()[0].id).unwrap())),
            ("delete_setting_profile", Box::new(|s| s.delete_setting_profile(&profile.id).unwrap())),
            ("delete_credential", Box::new(|s| s.delete_credential(&cred.id).unwrap())),
            ("save_connection (gelöscht)", Box::new(|s| s.save_connection(&gone).unwrap())),
            ("purge_deleted", Box::new(|s| assert_eq!(s.purge_deleted().unwrap(), 1))),
            ("delete_connection_hard", Box::new(|s| assert_eq!(s.delete_connection_hard(&conn.id).unwrap(), 1))),
        ];
        let mut before = snap(&s);
        verify_full(&before).expect("neue Datenbank");
        for (name, op) in &ops {
            op(&s);
            let after = snap(&s);
            assert!(!unchanged(&before, &after), "{name} hat nichts geschrieben");
            verify_upload(&before, &after, &uid).unwrap_or_else(|e| panic!("{name}: {e}"));
            before = after;
        }
        verify_full(&before).expect("Gesamtprüfung");
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);

        // OTP für den Server: `otp::server_blob` hier, `otp::open_stored` dort
        use remoteject_server::otp::{box_public, box_secret, open_stored, Stored};
        let sk = box_secret(&[5u8; 32]);
        let link = "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8&period=60&algorithm=SHA256";
        let blob = crate::otp::server_blob(&box_public(&sk), "uid-1", link).unwrap();
        let Stored::Totp(t) = open_stored(&sk, "uid-1", &blob) else { panic!("Server öffnet otp_server des Programms nicht") };
        let unix = 1_800_000_000;
        let code = crate::otp::Totp::parse(link).unwrap().code_at(unix);
        assert_eq!(t.check(&code, unix, 0), Some(unix / 60), "Server rechnet einen anderen Code");
        assert!(matches!(open_stored(&sk, "uid-2", &blob), Stored::Broken), "AAD otp-server:{{id}}");
        assert!(matches!(open_stored(&box_secret(&[6u8; 32]), "uid-1", &blob), Stored::OtherKey));
    }

    #[test]
    fn server_version_reads_health() {
        let dir = std::env::temp_dir().join(format!("rdpm-t3-sv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let srv = crate::testutil::TestServer::start(&dir, false);
        assert_eq!(server_version(&srv.target().base, "").unwrap(), env!("CARGO_PKG_VERSION"));
        assert!(HttpRemote::can_pause(&srv.target(), "").unwrap());
        drop(srv);
        assert!(server_version("http://127.0.0.1:9", "").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
