//! Kleine HTTP-Schicht für den Remoteject-Server: ureq mit eigener Zertifikatsprüfung
//! (`client::tls_config`).

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Antwort mit Status 2xx.
pub struct Resp {
    pub body: Vec<u8>,
    headers: Vec<(String, String)>,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Result<serde_json::Value, crate::fault::Fault> {
        serde_json::from_slice(&self.body).map_err(|err| format!("{}: {err}", crate::i18n::t("Antwort des Servers unlesbar", "Unreadable server response")).into())
    }
}

pub enum Fail {
    /// Keine Antwort (Netz, Zertifikat).
    Transport(String),
    /// Antwort des Remoteject-Servers mit Fehlerstatus, ihr JSON (`answer::fault`)
    Status(u16, serde_json::Value),
    /// Antwort, die nicht vom Remoteject-Server stammt: Fehlerstatus ohne JSON oder eine
    /// HTML-Seite (Reverse-Proxy ohne Server dahinter, oder ohne VPN der Webserver, der
    /// unter dem Namen öffentlich antwortet). Der Server schickt HTML nur auf "/", der Client
    /// fragt nur unter "/api/".
    Foreign(u16),
    /// Antwort größer als die Grenze (in Bytes), angekündigt oder beim Lesen bemerkt.
    TooLarge(u64),
}

/// JSON einer Fehlerantwort. `None`, wenn der Inhalt kein JSON-Objekt ist.
fn error_json(body: &[u8]) -> Option<serde_json::Value> {
    serde_json::from_slice::<serde_json::Value>(body).ok().filter(|v| v.is_object())
}

fn is_html(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("text/html"))
}

/// Größte Antwort, die angenommen wird (der Server nimmt Datenbanken bis 512 MB an).
const MAX_RESPONSE: u64 = 600 * 1024 * 1024;

/// Zeitlimits. Geschrieben wird im UI-Thread: ein fehlender oder stummer Server darf ihn nicht
/// lange aufhalten.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// Verbindungsaufbau
    pub connect: Duration,
    /// Ganze kleine Anfrage (Revision, Sperre, Anmeldung, Health), auch über eine wieder benutzte Verbindung
    pub api: Duration,
    /// Ganzes Holen oder Hochladen der Datei
    pub file: Duration,
}

pub const LIMITS: Limits = Limits { connect: Duration::from_secs(5), api: Duration::from_secs(15), file: Duration::from_secs(60) };

#[cfg(test)]
thread_local! {
    static TEST_LIMITS: std::cell::Cell<Option<Limits>> = const { std::cell::Cell::new(None) };
}

/// Kürzere Zeitlimits für alle Clients, die dieser Test-Thread danach anlegt.
#[cfg(test)]
pub fn set_test_limits(l: Limits) {
    TEST_LIMITS.with(|c| c.set(Some(l)));
}

fn limits() -> Limits {
    #[cfg(test)]
    if let Some(l) = TEST_LIMITS.with(|c| c.get()) {
        return l;
    }
    LIMITS
}

pub struct Client {
    /// Kleine Anfragen
    api: ureq::Agent,
    /// Datei holen und hochladen
    file: ureq::Agent,
    seen: Arc<Mutex<String>>,
}

impl Client {
    /// `pinned`: bestätigter Fingerabdruck des Servers, leer wenn noch keiner bestätigt ist.
    pub fn new(pinned: &str) -> Self {
        Self::with_limits(pinned, limits())
    }

    /// Wie `new`, mit eigenen Zeitlimits.
    pub fn with_limits(pinned: &str, l: Limits) -> Self {
        // Einer Umleitung folgt kein Anmelde- oder Einrichtungscode
        Self::build(pinned, l, 0)
    }

    /// Für die Releases im Netz: folgt Umleitungen, die Dateien liegen dort auf einem anderen Rechner.
    pub fn following(l: Limits) -> Self {
        Self::build("", l, 5)
    }

    fn build(pinned: &str, l: Limits, redirects: u32) -> Self {
        let seen = Arc::new(Mutex::new(String::new()));
        let tls = super::client::tls_config(pinned, seen.clone());
        let base = || ureq::AgentBuilder::new().tls_config(tls.clone()).timeout_connect(l.connect).redirects(redirects);
        // Limit für die ganze Anfrage: ureq 2 setzt ein Lese- und Schreiblimit nur bei einer neuen
        // Verbindung, eine wieder benutzte aus dem Pool hätte keins und hinge bei einem stummen
        // Server ewig. Das Gesamtlimit gilt auch dort.
        let api = base().timeout(l.api).build();
        let file = base().timeout(l.file).build();
        Client { api, file, seen }
    }

    /// Fingerabdruck eines abgelehnten Zertifikats (leer, wenn keins abgelehnt wurde).
    pub fn rejected_fingerprint(&self) -> String {
        self.seen.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Kleine Anfrage (Zeitlimit `Limits::api`).
    pub fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Result<Resp, Fail> {
        self.send_with(&self.api, method, url, headers, body, MAX_RESPONSE)
    }

    /// Datei holen oder hochladen (Zeitlimit `Limits::file`).
    pub fn send_file(&self, method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Result<Resp, Fail> {
        self.send_with(&self.file, method, url, headers, body, MAX_RESPONSE)
    }

    /// Wie `send` bzw. `send_file` (`file`), die Antwort höchstens `max` Bytes groß.
    pub fn send_max(&self, file: bool, method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, max: u64) -> Result<Resp, Fail> {
        self.send_with(if file { &self.file } else { &self.api }, method, url, headers, body, max.min(MAX_RESPONSE))
    }

    fn send_with(&self, agent: &ureq::Agent, method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, max: u64) -> Result<Resp, Fail> {
        // Ein abgelehntes Zertifikat gilt nur für diese Anfrage: ein späterer Netzfehler soll
        // nicht als Zertifikatswarnung erscheinen
        if let Ok(mut s) = self.seen.lock() {
            s.clear();
        }
        let mut req = agent.request(method, url);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        let res = match body {
            Some(b) => req.send_bytes(b),
            None => req.call(),
        };
        match res {
            Ok(r) => {
                if (300..400).contains(&r.status()) || is_html(r.header("content-type")) {
                    return Err(Fail::Foreign(r.status()));
                }
                // Angekündigte Größe vorab prüfen, gelesen wird ohnehin höchstens bis zur Grenze
                if r.header("content-length").and_then(|v| v.trim().parse::<u64>().ok()).is_some_and(|n| n > max) {
                    return Err(Fail::TooLarge(max));
                }
                let headers = r.headers_names().into_iter().filter_map(|k| r.header(&k).map(|v| (k.clone(), v.to_string()))).collect();
                let mut buf = vec![];
                r.into_reader().take(max + 1).read_to_end(&mut buf).map_err(|err| Fail::Transport(err.to_string()))?;
                if buf.len() as u64 > max {
                    return Err(Fail::TooLarge(max));
                }
                Ok(Resp { body: buf, headers })
            }
            Err(ureq::Error::Status(code, r)) => {
                let mut buf = vec![];
                let ct = r.header("content-type").map(str::to_string);
                let _ = r.into_reader().take(64 * 1024).read_to_end(&mut buf);
                match error_json(&buf) {
                    Some(msg) if !is_html(ct.as_deref()) => Err(Fail::Status(code, msg)),
                    _ => Err(Fail::Foreign(code)),
                }
            }
            Err(ureq::Error::Transport(t)) => Err(Fail::Transport(t.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    /// Einer Umleitung folgt der Client des Servers nicht: der Einrichtungscode ginge sonst mit
    #[test]
    fn server_client_does_not_follow_redirects() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api", l.local_addr().unwrap());
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.read(&mut [0u8; 4096]);
            s.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/fremd\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let r = super::Client::new("").send("GET", &url, &[("X-Init-Token", "geheim")], None);
        assert!(matches!(r, Err(super::Fail::Foreign(302))));
        t.join().unwrap();
    }
}
