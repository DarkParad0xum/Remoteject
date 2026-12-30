//! Abruf der Adressbücher vom RustDesk Server Pro mit API-Token, dazu das Aufnehmen eines Geräts
//! (`add`, die einzige Änderung). Vorbild sind
//! `res/ab.py` und `ab_model.dart` aus dem RustDesk-Repo. Antworten kommen von einem fremden
//! Server: jedes Feld darf fehlen oder einen anderen Typ haben, Mengen und Größen sind begrenzt.

use super::{Account, Book, Device, Loaded, DEVICE_LIST};
use crate::i18n::{t, tf};
use serde_json::Value;
use std::cell::Cell;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PAGE: usize = 100;
const MAX_DEVICES: usize = 10_000;
const MAX_BOOKS: usize = 500;
/// Grenzen je Antwort und für einen ganzen Abruf
const MAX_BODY: u64 = 16 * 1024 * 1024;
const MAX_TOTAL: u64 = 64 * 1024 * 1024;
const MAX_TIME: Duration = Duration::from_secs(120);
/// Längster Text eines Felds, längeres wird abgeschnitten
const MAX_TEXT: usize = 500;
/// `ShareRule.read` in `hbbs.dart`; 2 und 3 dürfen schreiben. Fehlt die Angabe, entscheidet der
/// Server beim Aufnehmen.
const READ_ONLY: u64 = 1;

/// Adresse auf `schema://host[:port]` gekürzt (Pfade wie `/login` aus dem Browser fallen weg),
/// ohne Schema `https`. `None`: keine brauchbare Adresse.
pub fn base_url(input: &str) -> Option<String> {
    let s = input.trim();
    let (scheme, rest) = match s.split_once("://") {
        Some((a, b)) => (a.to_ascii_lowercase(), b),
        None => ("https".to_string(), s),
    };
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let ok = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]_".contains(c));
    ok.then(|| format!("{scheme}://{host}"))
}

/// Läuft der Abruf unverschlüsselt?
pub fn plain_http(input: &str) -> bool {
    base_url(input).is_some_and(|u| u.starts_with("http://"))
}

enum Fail {
    /// Das gibt es für diesen Token oder auf diesem Server nicht (403, 404)
    Absent(String),
    Other(String),
}

impl Fail {
    fn text(self) -> String {
        match self {
            Fail::Absent(s) | Fail::Other(s) => s,
        }
    }
}

struct Api {
    agent: ureq::Agent,
    base: String,
    token: String,
    /// Fingerabdruck eines abgelehnten Zertifikats
    rejected: Arc<Mutex<String>>,
    /// Was der Abruf noch lesen darf, und bis wann
    budget: Cell<u64>,
    until: Instant,
}

impl Api {
    fn new(a: &Account) -> Result<Api, String> {
        let base = base_url(&a.url).ok_or_else(|| t("Die Adresse des RustDesk-Servers ist ungültig.", "The address of the RustDesk server is invalid.").to_string())?;
        let token = a.token.trim().to_string();
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(t("Der Token ist leer oder enthält ungültige Zeichen.", "The token is empty or contains invalid characters.").into());
        }
        let rejected = Arc::new(Mutex::new(String::new()));
        // Keine Weiterleitungen: der Token ginge sonst an einen anderen Server mit
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout_connect(Duration::from_secs(8))
            .timeout(Duration::from_secs(25))
            .tls_config(crate::server::client::tls_config("", rejected.clone()))
            .build();
        Ok(Api { agent, base, token, rejected, budget: Cell::new(MAX_TOTAL), until: Instant::now() + MAX_TIME })
    }

    fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value, Fail> {
        let mut req = self.agent.get(&format!("{}{path}", self.base));
        for (k, v) in query {
            req = req.query(k, v);
        }
        let body = self.send(req, None)?;
        self.object(&body)
    }

    /// Änderung; eine leere Antwort heißt Erfolg (`_jsonDecodeActionResp` in `ab_model.dart`).
    fn post(&self, path: &str, body: &Value) -> Result<(), Fail> {
        let answer = self.send(self.agent.post(&format!("{}{path}", self.base)), Some(body))?;
        if answer.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        self.object(&answer).map(|_| ())
    }

    fn send(&self, req: ureq::Request, json: Option<&Value>) -> Result<Vec<u8>, Fail> {
        if Instant::now() >= self.until {
            return Err(Fail::Other(t("Der RustDesk-Server braucht zu lange. Weniger Adressbücher auswählen hilft.", "The RustDesk server takes too long. Choosing fewer address books helps.").into()));
        }
        let max = MAX_BODY.min(self.budget.get());
        let req = req.set("Authorization", &format!("Bearer {}", self.token)).set("Accept", "application/json");
        let sent = match json {
            Some(v) => req.set("Content-Type", "application/json").send_string(&v.to_string()),
            None => req.call(),
        };
        let resp = match sent {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => return Err(status(code, r)),
            Err(ureq::Error::Transport(e)) => return Err(Fail::Other(self.unreachable(&e))),
        };
        if resp.status() >= 300 {
            let to = resp.header("Location").and_then(|l| l.contains("://").then(|| base_url(l)).flatten());
            return Err(Fail::Other(match to {
                Some(u) => tf("Der RustDesk-Server leitet auf {} weiter. Bitte diese Adresse eintragen.", "The RustDesk server redirects to {}. Please enter that address.", &[&u]),
                None => t("Der RustDesk-Server leitet weiter. Bitte die Adresse prüfen.", "The RustDesk server redirects. Please check the address.").into(),
            }));
        }
        let mut body = Vec::new();
        resp.into_reader()
            .take(max + 1)
            .read_to_end(&mut body)
            .map_err(|e| Fail::Other(tf("Antwort des RustDesk-Servers abgebrochen: {}", "Response of the RustDesk server aborted: {}", &[&short(&e.to_string())])))?;
        if body.len() as u64 > max {
            return Err(Fail::Other(t("Antwort des RustDesk-Servers zu groß.", "Response of the RustDesk server too large.").into()));
        }
        self.budget.set(max_left(self.budget.get(), body.len()));
        Ok(body)
    }

    fn object(&self, body: &[u8]) -> Result<Value, Fail> {
        // Alles außer einem Objekt ist keine Antwort eines RustDesk-Servers (und `v["data"].take()`
        // bräche daran ab)
        let v: Value = serde_json::from_slice(body)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| Fail::Other(t("Unter der Adresse antwortet kein RustDesk Server Pro (API-Port, meist 21114).", "No RustDesk Server Pro answers at this address (API port, usually 21114).").into()))?;
        match v.get("error") {
            Some(e) if !e.is_null() => Err(Fail::Other(format!("RustDesk: {}", short(e.as_str().unwrap_or("?"))))),
            _ => Ok(v),
        }
    }

    fn unreachable(&self, e: &ureq::Transport) -> String {
        if !self.rejected.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            return t("Dem Zertifikat des RustDesk-Servers vertraut Windows nicht.", "Windows does not trust the certificate of the RustDesk server.").into();
        }
        let why = std::error::Error::source(e).map(|s| s.to_string()).unwrap_or_else(|| e.kind().to_string());
        tf("{} ist nicht erreichbar: {}", "{} is not reachable: {}", &[&self.base, &short(&why)])
    }

    /// Alle Seiten einer Liste (`{"total": n, "data": [...]}`), höchstens `max` Einträge.
    fn pages(&self, path: &str, query: &[(&str, &str)], max: usize) -> Result<Vec<Value>, Fail> {
        self.pages_checked(path, query, max).map(|(v, _)| v)
    }

    /// Wie `pages`, dazu: ist die Liste vollständig?
    fn pages_checked(&self, path: &str, query: &[(&str, &str)], max: usize) -> Result<(Vec<Value>, bool), Fail> {
        let mut all = Vec::new();
        let mut complete = false;
        // Seiten zählen mit, damit auch winzige Seiten den Abruf nicht endlos festhalten
        for current in 1..=max.div_ceil(PAGE) * 10 {
            let (c, p) = (current.to_string(), PAGE.to_string());
            let mut q = vec![("current", c.as_str()), ("pageSize", p.as_str())];
            q.extend_from_slice(query);
            let mut v = self.get(path, &q)?;
            let total = v["total"].as_u64().unwrap_or(0) as usize;
            let data = match v["data"].take() {
                Value::Array(d) => d,
                // Eine leere Liste darf auch `null` sein
                other => {
                    complete = other.is_null() && all.len() >= total;
                    break;
                }
            };
            let n = data.len();
            all.extend(data);
            // Der Server darf kleinere Seiten liefern als verlangt, solange er die Summe nennt
            let done = if total > 0 { all.len() >= total } else { n < PAGE };
            if n == 0 || done || all.len() >= max {
                complete = done;
                break;
            }
        }
        all.truncate(max);
        Ok((all, complete))
    }

    fn devices(&self, guid: &str, left: usize) -> Result<Vec<Device>, Fail> {
        let mut v: Vec<Device> = self.pages("/api/ab/peers", &[("ab", guid)], left)?.iter().map(device).filter(|d| !d.id.is_empty()).collect();
        v.sort_by_cached_key(|d| d.label().to_lowercase());
        Ok(v)
    }
}

/// Steht das Gerät im Adressbuch? Eine unvollständige Liste ist kein Nein, sondern ein Fehler.
fn contains(api: &Api, guid: &str, id: &str) -> Result<bool, String> {
    let (v, complete) = api.pages_checked("/api/ab/peers", &[("ab", guid)], MAX_DEVICES).map_err(Fail::text)?;
    if v.iter().any(|x| device(x).id == id) {
        return Ok(true);
    }
    if complete {
        Ok(false)
    } else {
        Err(t("Der RustDesk-Server liefert das Adressbuch nicht vollständig. Ob das Gerät schon drinsteht, ist deshalb offen, aufgenommen wurde nichts.", "The RustDesk server does not return the complete address book. Whether the device is already in it is therefore unknown, nothing was added.").into())
    }
}

fn max_left(budget: u64, read: usize) -> u64 {
    budget.saturating_sub(read as u64)
}

fn status(code: u16, r: ureq::Response) -> Fail {
    match code {
        401 => Fail::Other(t("Der RustDesk-Server nimmt den Token nicht an (ungültig oder abgelaufen).", "The RustDesk server does not accept the token (invalid or expired).").into()),
        403 => Fail::Absent(t("Der Token darf das Adressbuch nicht lesen (Adressbuch-Berechtigung: Read-only fehlt).", "The token may not read the address book (address book permission: Read-only missing).").into()),
        404 => Fail::Absent(t("Diesen Abruf kennt der RustDesk-Server nicht. Gebraucht wird ein RustDesk Server Pro.", "The RustDesk server does not know this request. A RustDesk Server Pro is needed.").into()),
        _ => {
            let mut s = String::new();
            let _ = r.into_reader().take(400).read_to_string(&mut s);
            let why = serde_json::from_str::<Value>(&s).ok().and_then(|v| v["error"].as_str().map(short)).unwrap_or_default();
            Fail::Other(format!("RustDesk: HTTP {code} {why}").trim_end().to_string())
        }
    }
}

/// Text aus `v[k]`; Zahlen als Text, alles andere leer. Steuerzeichen werden Leerzeichen.
fn text(v: &Value, k: &str) -> String {
    match &v[k] {
        Value::String(s) => s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(MAX_TEXT).collect::<String>().trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// Meldung eines fremden Servers: eine Zeile, begrenzt.
fn short(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect::<String>().trim().to_string()
}

fn device(v: &Value) -> Device {
    Device {
        id: text(v, "id").replace(' ', ""),
        alias: text(v, "alias"),
        hostname: text(v, "hostname"),
        username: text(v, "username"),
        platform: text(v, "platform"),
        tags: v["tags"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(short)).take(50).collect()).unwrap_or_default(),
        note: text(v, "note"),
        // Ohne Kürzen: Leerzeichen können zum Kennwort gehören
        password: v["password"].as_str().unwrap_or_default().to_string(),
        ..Device::default()
    }
}

/// Eintrag der Geräteliste (`PeerPayload` in `hbbs.dart`): PC-Name, Benutzer und System stehen in
/// `info`, ein Kennwort gibt es nicht.
fn listed(v: &Value) -> Device {
    let info = match &v["info"] {
        Value::String(s) => serde_json::from_str(s).unwrap_or_default(),
        o => o.clone(),
    };
    let first = |a: String, b: String| if a.is_empty() { b } else { a };
    Device {
        id: text(v, "id").replace(' ', ""),
        hostname: first(text(&info, "device_name"), text(v, "device_name")),
        username: text(&info, "username"),
        platform: text(&info, "os").split(" / ").next().unwrap_or("").to_string(),
        note: text(v, "note"),
        group: text(v, "device_group_name"),
        owner: text(v, "user_name"),
        last_online: local_time(&text(v, "last_online")),
        ..Device::default()
    }
}

/// `2026-12-17T10:00:00.123` (UTC, so rechnet `res/devices.py`) als Ortszeit; sonst leer.
fn local_time(s: &str) -> String {
    let secs = s.get(..19).unwrap_or("").replace(' ', "T");
    chrono::NaiveDateTime::parse_from_str(&secs, "%Y-%m-%dT%H:%M:%S").map(|d| d.and_utc().with_timezone(&chrono::Local).format(&crate::i18n::date_time_format("%H:%M")).to_string()).unwrap_or_default()
}

/// Gemeinsames Kennwort eines geteilten Adressbuchs aus `info` (Objekt oder JSON als Text).
fn book_password(v: &Value) -> String {
    match &v["info"] {
        Value::Object(o) => o.get("password").and_then(Value::as_str).unwrap_or_default().to_string(),
        Value::String(s) => serde_json::from_str::<Value>(s).ok().and_then(|i| i["password"].as_str().map(str::to_string)).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Persönliches und geteilte Adressbücher samt Geräten, dazu die Geräteliste. Was der Token nicht
/// darf oder der Server nicht kennt, fehlt einfach; fehlt alles, ist das der Fehler. Scheitert nur
/// die Geräteliste oder ist ein einzelnes Adressbuch gesperrt, kommt der Rest mit einem Hinweis. Abgewählte Adressbücher
/// (`Account::only`) kommen ohne Geräte.
pub fn fetch(a: &Account) -> Result<Loaded, String> {
    // Auch wenn der Server den Token in einer Meldung zurückschickt, steht er nie in einer
    let hide = |s: String| s.replace(a.token.trim(), "***");
    load(a, &Api::new(a)?).map(|l| Loaded { note: l.note.map(hide), ..l }).map_err(hide)
}

fn load(a: &Account, api: &Api) -> Result<Loaded, String> {
    let mut books = Vec::new();
    let mut absent = None;
    match api.get("/api/ab/personal", &[]) {
        Ok(v) => {
            let guid = text(&v, "guid");
            if !guid.is_empty() {
                books.push(Book { shown: a.shows(&guid), guid, name: t("Mein Adressbuch", "My address book").into(), password: String::new(), devices: Vec::new(), writable: true, shared: false });
            }
        }
        Err(Fail::Absent(e)) => absent = Some(e),
        Err(e) => return Err(e.text()),
    }
    match api.pages("/api/ab/shared/profiles", &[], MAX_BOOKS) {
        Ok(v) => {
            let mut shared: Vec<Book> = v.iter().map(|p| Book { shown: a.shows(&text(p, "guid")), guid: text(p, "guid"), name: text(p, "name"), password: book_password(p), devices: Vec::new(), writable: p["rule"].as_u64() != Some(READ_ONLY), shared: true }).filter(|b| !b.guid.is_empty()).collect();
            shared.sort_by_cached_key(|b| b.name.to_lowercase());
            books.extend(shared);
            absent = None;
        }
        Err(Fail::Absent(_)) => {}
        Err(e) => return Err(e.text()),
    }
    let mut left = MAX_DEVICES;
    let mut note = None;
    for b in books.iter_mut().filter(|b| b.shown) {
        if left == 0 {
            break;
        }
        match api.devices(&b.guid, left) {
            Ok(d) => b.devices = d,
            // Ein gesperrtes oder gerade entferntes Adressbuch nimmt den übrigen nichts weg
            Err(Fail::Absent(e)) => note = Some(format!("{}: {e}", b.name)),
            Err(e) => return Err(e.text()),
        }
        left -= b.devices.len().min(left);
    }
    let list = |shown, devices| Book { guid: DEVICE_LIST.into(), name: t("Geräteliste", "Device list").into(), password: String::new(), devices, shown, writable: false, shared: true };
    if !a.shows(DEVICE_LIST) && !books.is_empty() {
        books.push(list(false, Vec::new()));
        return Ok(Loaded { books, note });
    }
    match api.pages("/api/devices", &[], MAX_DEVICES) {
        Ok(v) => {
            let mut devices: Vec<Device> = v.iter().map(listed).filter(|d| !d.id.is_empty()).collect();
            devices.sort_by_cached_key(|d| d.label().to_lowercase());
            books.push(list(a.shows(DEVICE_LIST), devices));
        }
        // Weder Adressbuch noch Geräteliste
        Err(Fail::Absent(_)) if books.is_empty() && absent.is_some() => return Err(absent.unwrap_or_default()),
        Err(Fail::Absent(_)) => {}
        Err(Fail::Other(e)) if books.is_empty() => return Err(e),
        Err(Fail::Other(e)) => note = Some(format!("{}: {e}", t("Geräteliste", "Device list"))),
    }
    Ok(Loaded { books, note })
}

/// Nimmt ein Gerät der Geräteliste in ein Adressbuch auf, mit den Feldern von `toCustomJson` in
/// `peer_model.dart`. `false`: es steht schon drin, dann bleibt der Eintrag, wie er ist. Gefragt
/// wird dafür der Server, der Stand im Baum kann alt oder das Adressbuch abgewählt sein.
pub fn add(a: &Account, guid: &str, d: &Device) -> Result<bool, String> {
    let hide = |s: String| s.replace(a.token.trim(), "***");
    put(&Api::new(a)?, guid, d).map_err(hide)
}

fn put(api: &Api, guid: &str, d: &Device) -> Result<bool, String> {
    // Die Kennung kommt vom Server und steht im Pfad
    if guid.is_empty() || !guid.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) {
        return Err(t("Die Kennung des Adressbuchs ist ungültig.", "The ID of the address book is invalid.").into());
    }
    if contains(api, guid, &d.id)? {
        return Ok(false);
    }
    let body = serde_json::json!({ "id": d.id, "username": d.username, "hostname": d.hostname, "platform": platform(&d.platform), "alias": d.alias, "tags": [] });
    match api.post(&format!("/api/ab/peer/add/{guid}"), &body) {
        Ok(()) => Ok(true),
        Err(Fail::Absent(_)) => Err(t(
            "Der Token darf nicht in dieses Adressbuch schreiben. Gebraucht wird Adressbuch-Berechtigung: Read and write, und das Adressbuch muss für dich zum Schreiben freigegeben sein.",
            "The token may not write to this address book. It needs address book permission: Read and write, and the address book must be shared with you for writing.",
        )
        .into()),
        // Riss die Verbindung erst nach dem Speichern ab, steht es trotzdem drin: nachsehen
        Err(Fail::Other(e)) => match contains(api, guid, &d.id) {
            Ok(true) => Ok(true),
            Ok(false) => Err(e),
            Err(_) => Err(format!("{e}\n{}", t("Ob das Gerät aufgenommen wurde, ist unklar. Bitte im Adressbuch nachsehen.", "Whether the device was added is unclear. Please check the address book."))),
        },
    }
}

/// Schreibweise der Adressbücher (`_platform` in `hbbs.dart`), daran hängt dort das Symbol.
fn platform(os: &str) -> &str {
    match os.to_lowercase().as_str() {
        "windows" => "Windows",
        "linux" => "Linux",
        "macos" => "Mac OS",
        "android" => "Android",
        _ => os,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};

    pub(crate) type Answer = (u16, String, String);

    /// Nachgestellter RustDesk-Server: `answer` bekommt Pfad samt Abfrage und den Kopf
    /// `Authorization`, liefert Status, weitere Köpfe und Inhalt.
    pub(crate) fn fake(answer: impl Fn(&str, &str) -> Answer + Send + 'static) -> String {
        fake_rw(move |m, p, auth_or_body| if m == "GET" { answer(p, auth_or_body) } else { plain(405) })
    }

    /// Wie `fake`, auch für Änderungen: `answer` bekommt Methode, Pfad und bei GET den Kopf
    /// `Authorization`, sonst den Inhalt.
    pub(crate) fn fake_rw(answer: impl Fn(&str, &str, &str) -> Answer + Send + 'static) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                serve(s, &answer);
            }
        });
        url
    }

    fn serve(mut s: TcpStream, answer: &impl Fn(&str, &str, &str) -> Answer) {
        let mut buf = Vec::new();
        let mut b = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            match s.read(&mut b) {
                Ok(n) if n > 0 => buf.extend_from_slice(&b[..n]),
                _ => return,
            }
        }
        let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = String::from_utf8_lossy(&buf[..end]).to_string();
        let len: usize = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).and_then(|n| n.trim().parse().ok()).unwrap_or(0);
        while buf.len() < end + len {
            match s.read(&mut b) {
                Ok(n) if n > 0 => buf.extend_from_slice(&b[..n]),
                _ => return,
            }
        }
        let sent = String::from_utf8_lossy(&buf[end..]).to_string();
        let method = head.split(' ').next().unwrap_or("").to_string();
        let path = head.split(' ').nth(1).unwrap_or("").to_string();
        let auth = head.lines().find_map(|l| l.strip_prefix("Authorization: ")).unwrap_or("").to_string();
        let (code, extra, body) = answer(&method, &path, if method == "GET" { &auth } else { &sent });
        let _ = write!(s, "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}", body.len());
    }

    pub(crate) fn account(url: &str) -> Account {
        Account { url: url.into(), token: "tok-123".into(), ..Account::default() }
    }

    fn books(url: &str) -> Vec<Book> {
        fetch(&account(url)).unwrap_or_else(|e| panic!("{e}")).books
    }

    pub(crate) fn json(s: &str) -> Answer {
        (200, String::new(), s.to_string())
    }

    pub(crate) fn plain(code: u16) -> Answer {
        (code, String::new(), String::new())
    }

    /// Aufnehmen: prüft vorher, ob es schon drinsteht, schickt die Felder des Clients und nimmt eine
    /// leere Antwort als Erfolg; ohne Recht ein verständlicher Grund, nie der Token.
    #[test]
    fn add_device() {
        let sent = Arc::new(Mutex::new(Vec::<String>::new()));
        let s = sent.clone();
        let url = fake_rw(move |m, p, body| match (m, p) {
            ("GET", p) if p.contains("ab=halb") => json(r#"{"total":5,"data":[]}"#),
            ("GET", p) if p.contains("ab=null") => json(r#"{"data":null}"#),
            // Gespeichert, aber die Antwort taugt nichts: beim Nachsehen steht es drin
            ("GET", p) if p.contains("ab=doch") && s.lock().unwrap().iter().any(|x| x == "doch") => json(r#"{"data":[{"id":"4711"}]}"#),
            ("POST", "/api/ab/peer/add/doch") => {
                s.lock().unwrap().push("doch".into());
                plain(502)
            }
            ("GET", p) if p.contains("ab=voll") => json(r#"{"data":[{"id":"4711","alias":"Alt"}]}"#),
            ("GET", _) => json(r#"{"data":[]}"#),
            ("POST", "/api/ab/peer/add/zu") => plain(403),
            ("POST", "/api/ab/peer/add/grund") => json(r#"{"error":"limit tok-123"}"#),
            ("POST", "/api/ab/peer/add/seite") => json("<html>"),
            ("POST", p) => {
                s.lock().unwrap().push(format!("{p} {body}"));
                plain(200)
            }
            _ => plain(500),
        });
        let d = Device { id: "4711".into(), username: "max".into(), hostname: "PC-1".into(), platform: "windows".into(), note: "intern".into(), ..Device::default() };
        let a = account(&url);
        assert_eq!(add(&a, "leer-1", &d), Ok(true));
        let got = sent.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        let (path, body) = got[0].split_once(' ').unwrap();
        assert_eq!(path, "/api/ab/peer/add/leer-1");
        assert_eq!(serde_json::from_str::<Value>(body).unwrap(), serde_json::json!({"id": "4711", "username": "max", "hostname": "PC-1", "platform": "Windows", "alias": "", "tags": []}));
        assert_eq!(add(&a, "voll", &d), Ok(false));
        assert!(add(&a, "zu", &d).unwrap_err().contains("Read and write"));
        let e = add(&a, "grund", &d).unwrap_err();
        assert!(e.contains("limit ***"), "{e}");
        assert!(add(&a, "seite", &d).is_err());
        for bad in ["", "a/b", "../x", "a?b", "a b"] {
            assert!(add(&a, bad, &d).is_err(), "{bad:?}");
        }
        assert!(add(&a, "halb", &d).is_err(), "unvollständige Liste: nichts aufnehmen");
        assert_eq!(sent.lock().unwrap().len(), 1, "sonst nichts geschrieben");
        assert_eq!(add(&a, "null", &d), Ok(true));
        assert_eq!(add(&a, "doch", &d), Ok(true));
    }

    /// Nur ausdrücklich lesend freigegebene Adressbücher sind gesperrt, die Geräteliste immer.
    #[test]
    fn writable_books() {
        let url = fake(|p, _| {
            json(if p.contains("personal") { r#"{"guid":"p"}"# } else if p.contains("profiles") { r#"{"data":[{"guid":"a","name":"A","rule":1},{"guid":"b","name":"B","rule":2},{"guid":"c","name":"C","rule":3},{"guid":"d","name":"D"}]}"# } else { r#"{"data":[]}"# })
        });
        assert_eq!(books(&url).iter().map(|b| (b.guid.as_str(), b.writable, b.shared)).collect::<Vec<_>>(), [("p", true, false), ("a", false, true), ("b", true, true), ("c", true, true), ("d", true, true), (DEVICE_LIST, false, true)]);
    }

    #[test]
    fn base_url_is_cleaned() {
        assert_eq!(base_url(" https://rd.example.test/#/login ").as_deref(), Some("https://rd.example.test"));
        assert_eq!(base_url("rd.example.test:443").as_deref(), Some("https://rd.example.test:443"));
        assert_eq!(base_url("HTTP://192.0.2.5:21114/").as_deref(), Some("http://192.0.2.5:21114"));
        for bad in ["", "https://", "ftp://x", "file:///c:/x", "https://a b", "https://user@host", "https://x\r\ny"] {
            assert_eq!(base_url(bad), None, "{bad:?}");
        }
        assert!(plain_http("http://x:21114") && !plain_http("x") && !plain_http(""));
    }

    /// Persönliches und geteilte Bücher, Geräte über mehrere Seiten (kleiner als verlangt),
    /// Kennwörter von Gerät und Buch, Token in jedem Aufruf.
    #[test]
    fn reads_books_and_pages() {
        let url = fake(|path, auth| {
            if auth != "Bearer tok-123" {
                return plain(401);
            }
            if path.starts_with("/api/devices") {
                return plain(403);
            }
            if path.starts_with("/api/ab/personal") {
                return json(r#"{"guid":"p1"}"#);
            }
            if path.starts_with("/api/ab/shared/profiles") {
                return json(r#"{"total":2,"data":[{"guid":"s2","name":"Werkstatt","info":"{\"password\":\"alt\"}"},{"guid":"s1","name":"clients","info":{"password":"b&ch"}}]}"#);
            }
            let cur: usize = path.split("current=").nth(1).unwrap().split('&').next().unwrap().parse().unwrap();
            if path.contains("ab=s1") {
                // 5 Geräte, der Server liefert nur 2 je Seite
                let d: Vec<String> = ((cur - 1) * 2..(cur * 2).min(5)).map(|i| format!(r#"{{"id":"10{i}","alias":"PC-{}","tags":["a"],"password":"p{i}","online":true}}"#, 9 - i)).collect();
                return json(&format!(r#"{{"total":5,"data":[{}]}}"#, d.join(",")));
            }
            if path.contains("ab=p1") {
                return json(r#"{"total":2,"data":[{"id":123456789,"alias":null,"hostname":"NB-01","tags":null,"hash":"xx"},{"alias":"ohne ID"}]}"#);
            }
            json(r#"{"total":0,"data":[]}"#)
        });
        let b = books(&url);
        assert_eq!(b.iter().map(|b| (b.guid.as_str(), b.devices.len())).collect::<Vec<_>>(), [("p1", 1), ("s1", 5), ("s2", 0)]);
        assert_eq!((b[0].devices[0].id.as_str(), b[0].devices[0].label().as_str()), ("123456789", "NB-01"));
        assert_eq!(b[1].devices.iter().map(|d| d.label()).collect::<Vec<_>>(), ["PC-5", "PC-6", "PC-7", "PC-8", "PC-9"], "nach Namen");
        assert_eq!((b[1].password.as_str(), b[2].password.as_str()), ("b&ch", "alt"));
        assert_eq!(b[1].devices[4].password, "p0");
    }

    /// Ohne persönliches Adressbuch (404) zählen die geteilten; fehlt beides, kommt der Grund.
    #[test]
    fn one_kind_is_enough() {
        let url = fake(|p, _| if p.starts_with("/api/ab/personal") || p.starts_with("/api/devices") { plain(404) } else if p.contains("profiles") { json(r#"{"data":[{"guid":"s","name":"S"}]}"#) } else { json(r#"{"data":[{"id":"1"}]}"#) });
        let b = books(&url);
        assert_eq!((b.len(), b[0].devices.len()), (1, 1));
        let url = fake(|_, _| plain(403));
        assert!(fetch(&account(&url)).err().unwrap().contains("Read"));
    }

    /// Ein einzelnes gesperrtes Adressbuch nimmt den übrigen nichts weg, es kommt mit Hinweis leer.
    #[test]
    fn one_locked_book_keeps_the_others() {
        let url = fake(|p, _| match p {
            _ if p.starts_with("/api/ab/personal") || p.starts_with("/api/devices") => plain(404),
            _ if p.contains("profiles") => json(r#"{"data":[{"guid":"a","name":"Gesperrt"},{"guid":"b","name":"Offen"}]}"#),
            _ if p.contains("ab=a") => plain(403),
            _ => json(r#"{"data":[{"id":"1"}]}"#),
        });
        let l = fetch(&account(&url)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(l.books.iter().map(|b| b.devices.len()).collect::<Vec<_>>(), [0, 1]);
        assert!(l.note.unwrap().starts_with("Gesperrt: "));
    }

    /// Geräteliste: steht zuletzt, Angaben aus `info` (Objekt oder Text), Ortszeit; geht auch ganz
    /// ohne Recht auf Adressbücher. Scheitert nur sie, bleiben die Adressbücher mit Hinweis.
    #[test]
    fn device_list() {
        let url = fake(|p, _| {
            if !p.starts_with("/api/devices") {
                return plain(403);
            }
            json(r#"{"total":2,"data":[{"id":"22","info":{"device_name":"PC-B","username":"max","os":"windows / 11"},"user_name":"admin","device_group_name":"Halle","last_online":"2026-12-17T10:00:00.5","note":null},{"id":"11","info":"{\"device_name\":\"pc-a\"}","last_online":7}]}"#)
        });
        let b = books(&url);
        assert_eq!((b.len(), b[0].guid.as_str()), (1, DEVICE_LIST));
        let d = &b[0].devices;
        assert_eq!((d[0].label().as_str(), d[1].label().as_str(), d[1].last_online.as_str()), ("max@PC-B", "pc-a", ""));
        assert_eq!((d[0].username.as_str(), d[0].platform.as_str(), d[0].owner.as_str(), d[0].group.as_str()), ("max", "windows", "admin", "Halle"));
        let utc = chrono::NaiveDate::from_ymd_opt(2026, 12, 17).unwrap().and_hms_opt(10, 0, 0).unwrap().and_utc();
        assert_eq!(d[0].last_online, utc.with_timezone(&chrono::Local).format("%d.%m.%Y %H:%M").to_string());
        let url = fake(|p, _| if p.starts_with("/api/devices") { plain(500) } else if p.contains("personal") { json(r#"{"guid":"p"}"#) } else { json(r#"{"data":[]}"#) });
        let l = fetch(&account(&url)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(l.books.len(), 1);
        assert!(l.note.unwrap().contains("500"));
    }

    /// Abgewählte Adressbücher stehen mit Namen da, ihre Geräte werden nicht geholt.
    #[test]
    fn unselected_books_are_not_fetched() {
        let url = fake(|p, _| {
            if p.contains("ab=s2") || p.starts_with("/api/devices") {
                return plain(500);
            }
            json(if p.contains("personal") { r#"{"guid":"p"}"# } else if p.contains("profiles") { r#"{"data":[{"guid":"s1","name":"A"},{"guid":"s2","name":"B"}]}"# } else { r#"{"data":[{"id":"1"}]}"# })
        });
        let a = Account { only: Some(vec!["s1".into()]), ..account(&url) };
        let l = fetch(&a).unwrap_or_else(|e| panic!("{e}"));
        assert!(l.note.is_none());
        assert_eq!(l.books.iter().map(|b| (b.guid.as_str(), b.shown, b.devices.len())).collect::<Vec<_>>(), [("p", false, 0), ("s1", true, 1), ("s2", false, 0), (DEVICE_LIST, false, 0)]);
    }

    /// Fehler sind verständlich und verraten den Token nie; eine Weiterleitung wird nicht verfolgt.
    #[test]
    fn errors_are_clear_and_hide_the_token() {
        let hit = Arc::new(Mutex::new(false));
        let h = hit.clone();
        let other = fake(move |_, _| {
            *h.lock().unwrap() = true;
            json("{}")
        });
        let cases = vec![
            (fake(|_, _| plain(401)), "Token"),
            (fake(|_, _| json("<html>")), "21114"),
            (fake(|_, _| json("[]")), "21114"),
            (fake(|p, _| if p.contains("personal") { json(r#"{"guid":"p"}"#) } else { json("[]") }), "21114"),
            (fake(|_, _| json(r#"{"error":"bad token tok-123"}"#)), "bad token ***"),
            (fake(|_, _| json(r#"{"error":"Böse\nZeile"}"#)), "Böse Zeile"),
            (fake(|_, _| (500, String::new(), r#"{"error":"kaputt"}"#.into())), "HTTP 500 kaputt"),
            (fake(move |_, _| (302, format!("Location: {other}/api\r\n"), String::new())), "127.0.0.1"),
            ("http://127.0.0.1:1".into(), "127.0.0.1:1"),
            ("ftp://x".into(), ""),
        ];
        for (url, want) in cases {
            let e = fetch(&account(&url)).err().unwrap_or_else(|| panic!("{url}"));
            assert!(e.contains(want) && !e.contains("tok-123") && !e.contains('\n'), "{url}: {e}");
        }
        assert!(!*hit.lock().unwrap(), "Weiterleitung nicht verfolgt");
        let mut a = account("http://127.0.0.1:1");
        a.token = "x\r\nHost: y".into();
        assert!(fetch(&a).is_err());
    }

    /// Ein Server, der immer wieder volle Seiten liefert, hält den Abruf nicht endlos fest.
    #[test]
    fn endless_pages_stop() {
        let page = format!(r#"{{"data":[{}]}}"#, vec![r#"{"id":"7"}"#; PAGE].join(","));
        let url = fake(move |p, _| if p.contains("personal") { json(r#"{"guid":"p"}"#) } else if p.contains("profiles") { json(r#"{"data":[]}"#) } else { json(&page) });
        assert_eq!(books(&url)[0].devices.len(), MAX_DEVICES);
    }
}
