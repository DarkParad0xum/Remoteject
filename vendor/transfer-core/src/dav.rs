//! WebDAV (RFC 4918) über HTTP/HTTPS: PROPFIND, MKCOL, DELETE, MOVE, GET, PUT, PROPPATCH.
//! Einträge als
//! `FileEntry`, Fehler als `RemoteError`, Texte über `tr()`.

use crate::files::FileEntry;
use crate::i18n::tr;
use crate::remote::RemoteError;
use chrono::NaiveDateTime;
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use url::Url;

/// Zeichen, die in einem Pfadsegment unkodiert bleiben.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

pub const PROPFIND_BODY: &str = concat!(
    r#"<?xml version="1.0" encoding="utf-8" ?>"#,
    r#"<D:propfind xmlns:D="DAV:" xmlns:Z="urn:schemas-microsoft-com:"><D:prop>"#,
    r#"<D:resourcetype/><D:getcontentlength/><D:getlastmodified/><D:creationdate/>"#,
    r#"<D:getcontenttype/><D:getetag/><D:displayname/>"#,
    r#"<Z:Win32LastModifiedTime/><Z:Win32CreationTime/>"#,
    r#"</D:prop></D:propfind>"#
);

const MS: &str = "urn:schemas-microsoft-com:";

/// URL zu einem Pfad unter der WebDAV-Wurzel `base` (endet mit `/`); jedes Segment prozent-
/// kodiert, ein `/` am Ende bleibt.
pub fn url_for(base: &Url, path: &str) -> String {
    let mut s = base.as_str().to_string();
    let parts: Vec<String> = path.split('/').filter(|t| !t.is_empty()).map(|t| utf8_percent_encode(t, SEGMENT).to_string()).collect();
    s.push_str(&parts.join("/"));
    if path.ends_with('/') && !parts.is_empty() {
        s.push('/');
    }
    s
}

fn decode(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().to_string()
}

/// `href` einer Antwort (absolut oder relativ, prozent-kodiert) als Pfad unter der Wurzel;
/// `None`, wenn er außerhalb liegt. `base_path` ist der dekodierte Pfad der Wurzel mit `/`.
pub fn href_to_path(base: &Url, base_path: &str, href: &str) -> Option<String> {
    let abs = base.join(href).ok()?;
    let p = decode(abs.path());
    if let Some(rest) = p.strip_prefix(base_path) {
        return Some(format!("/{rest}"));
    }
    if format!("{p}/") == base_path {
        return Some("/".into());
    }
    None
}

/// Zeit als RFC 1123 (so schreiben es die meisten Server) oder ISO 8601, in UTC.
fn parse_time(v: &str) -> Option<NaiveDateTime> {
    httpdate::parse_http_date(v)
        .ok()
        .map(|t| chrono::DateTime::<chrono::Utc>::from(t).naive_utc())
        .or_else(|| chrono::DateTime::parse_from_rfc3339(v).ok().map(|d| d.naive_utc()))
}

/// PROPFIND-Antwort (multistatus) als (Pfad, Eintrag). Ordner enden mit `/`; Win32-Zeiten
/// haben Vorrang vor getlastmodified; propstat mit anderem Status als 200 zählt nicht.
pub fn parse_multistatus(xml: &str, base: &Url, base_path: &str) -> Result<Vec<(String, FileEntry)>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|_| tr("The PROPFIND answer is not valid XML."))?;
    let dav = |n: &roxmltree::Node, name: &str| n.is_element() && n.tag_name().name() == name && n.tag_name().namespace() == Some("DAV:");
    if !doc.descendants().any(|n| dav(&n, "multistatus")) {
        return Err(tr("The PROPFIND answer has no multistatus element."));
    }
    let mut out = Vec::new();
    for resp in doc.descendants().filter(|n| dav(n, "response")) {
        let Some(href) = resp.children().find(|n| dav(n, "href")).and_then(|n| n.text()) else { continue };
        let Some(mut path) = href_to_path(base, base_path, href.trim()) else { continue };
        let mut e = FileEntry::default();
        let (mut modified, mut win_modified) = (None, None);
        for ps in resp.children().filter(|n| dav(n, "propstat")) {
            let ok = ps.children().find(|n| dav(n, "status")).and_then(|n| n.text()).map(|s| s.contains(" 200")).unwrap_or(true);
            if !ok {
                continue;
            }
            let Some(prop) = ps.children().find(|n| dav(n, "prop")) else { continue };
            for p in prop.children().filter(|n| n.is_element()) {
                let v = p.text().unwrap_or("").trim();
                if p.tag_name().namespace() == Some(MS) {
                    if p.tag_name().name() == "Win32LastModifiedTime" {
                        win_modified = parse_time(v);
                    }
                    continue;
                }
                match p.tag_name().name() {
                    "resourcetype" => e.is_dir = p.children().any(|c| dav(&c, "collection")),
                    "getcontentlength" => e.size = v.parse().unwrap_or(0),
                    "getlastmodified" => modified = parse_time(v),
                    _ => {}
                }
            }
        }
        e.modified = win_modified.or(modified).map(crate::files::utc_to_local_now_offset);
        if e.is_dir {
            e.size = 0;
            if !path.ends_with('/') {
                path.push('/');
            }
        }
        e.name = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_string();
        e.hidden = e.name.starts_with('.');
        out.push((path, e));
    }
    Ok(out)
}

/// PROPPATCH-Inhalt für die Änderungszeit (RFC 1123 in UTC).
pub fn proppatch_body(mtime: std::time::SystemTime) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" ?>"#,
            r#"<D:propertyupdate xmlns:D="DAV:" xmlns:Z="urn:schemas-microsoft-com:"><D:set><D:prop>"#,
            "<Z:Win32LastModifiedTime>{}</Z:Win32LastModifiedTime>",
            "</D:prop></D:set></D:propertyupdate>"
        ),
        httpdate::fmt_http_date(mtime)
    )
}

/// Jeder propstat-Status 2xx?
pub fn proppatch_ok(xml: &str) -> bool {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return false };
    doc.descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "status" && n.tag_name().namespace() == Some("DAV:"))
        .all(|n| {
            let t = n.text().unwrap_or("").trim();
            t.len() >= 12 && t[9..12].parse::<u16>().map(|c| (200..300).contains(&c)).unwrap_or(false)
        })
}

/// Wobei ein HTTP-Fehler auftrat (für die Meldung).
#[derive(Clone, Copy, Debug)]
pub enum Doing {
    Props,
    Mkcol,
    Delete,
    Move,
    Download,
    Upload,
    SetProps,
}

/// HTTP-Status als `RemoteError` mit verständlichem Text; 401 wird `Login`.
pub fn status_error(status: u16, doing: Doing) -> RemoteError {
    let during = match doing {
        Doing::Props => tr("retrieving properties"),
        Doing::Mkcol => tr("creating the folder"),
        Doing::Delete => tr("deleting"),
        Doing::Move => tr("moving"),
        Doing::Download => tr("downloading"),
        Doing::Upload => tr("uploading"),
        Doing::SetProps => tr("setting properties"),
    };
    let text = match status {
        401 => tr("Authentication failed. Check username and password"),
        403 => tr("Forbidden"),
        404 => tr("Not Found"),
        405 => tr("Method not allowed by the server"),
        407 => tr("Proxy authentication required"),
        409 => tr("Conflict, the parent folder may be missing"),
        412 => tr("Precondition failed, the target may already exist"),
        413 => tr("File too large for the server"),
        423 => tr("Resource is locked"),
        429 => tr("Too many requests"),
        500 => tr("Internal server error"),
        502 => tr("Bad gateway"),
        503 => tr("Service unavailable"),
        507 => tr("Not enough space on the server"),
        _ => tr("Unexpected answer"),
    };
    let msg = format!("{} ({during}): {text} (HTTP {status})", tr("WebDAV error"));
    if status == 401 { RemoteError::Login(msg) } else { RemoteError::Server(msg) }
}

// ---------- Client ----------

use crate::remote::{Abort, LogKind, Logger, TrustRequest};
use std::io::Read;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Angaben für eine WebDAV-Verbindung (aus Seite und Einstellungen).
#[derive(Clone)]
pub struct DavOptions {
    pub host: String,
    pub port: u16,
    pub https: bool,
    /// Wurzel auf dem Server, etwa /remote.php/dav/files/pat/
    pub root: String,
    pub user: String,
    pub pass: String,
    pub timeout: Duration,
    pub trusted: Vec<String>,
    pub proxy: Option<crate::proxy::Proxy>,
    pub bind: Option<IpAddr>,
    pub translate_f: bool,
    pub full_destination: bool,
    pub mkcol_no_slash: bool,
    pub no_props: bool,
}

pub struct Dav {
    client: reqwest::blocking::Client,
    base: Url,
    base_path: String,
    user: String,
    pass: String,
    digest: Option<digest_auth::WwwAuthenticateHeader>,
    translate_f: bool,
    full_destination: bool,
    mkcol_no_slash: bool,
    no_props: bool,
    /// Frist ohne Fortschritt: Antwort-Kopf, jeder Lesevorgang, beim PUT jeder Block.
    timeout: Duration,
    /// Aktueller Ordner relativ zur Wurzel, "/" oder "/a/b" (ohne Schrägstrich am Ende).
    pub cwd: String,
    last_raw: String,
    /// `Location` der letzten Antwort
    last_redirect: Option<String>,
    log: Logger,
}

/// Pfad `p` (absolut oder relativ zu `cwd`) normalisiert, ohne Schrägstrich am Ende.
fn resolve(cwd: &str, p: &str) -> String {
    let joined = if p.starts_with('/') { p.to_string() } else { format!("{cwd}/{p}") };
    let mut parts: Vec<&str> = Vec::new();
    for s in joined.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    format!("/{}", parts.join("/"))
}

fn parent_of(p: &str) -> String {
    resolve(p, "..")
}

fn net_error(e: &reqwest::Error) -> RemoteError {
    let mut text = e.to_string();
    let mut q: Option<&dyn std::error::Error> = std::error::Error::source(e);
    while let Some(s) = q {
        text = format!("{text}: {s}");
        q = s.source();
    }
    if e.is_timeout() {
        return RemoteError::Other(format!("{}: {text}", tr("Timeout")));
    }
    RemoteError::Other(text)
}

/// Zählt `</x:response>` in einer stückweise ankommenden Multistatus-Antwort.
/// Ein Tag kann über zwei Stücke reichen, deshalb bleibt das Ende des vorigen Stücks stehen.
#[derive(Default)]
struct EntryCount {
    n: usize,
    tail: Vec<u8>,
}

impl EntryCount {
    fn feed(&mut self, part: &[u8]) {
        const END: &[u8] = b"response>";
        let old = self.tail.len();
        let mut buf = std::mem::take(&mut self.tail);
        buf.extend_from_slice(part);
        for i in 0..buf.len().saturating_sub(END.len() - 1) {
            if &buf[i..i + END.len()] != END || i + END.len() <= old {
                continue;
            }
            // davor "</" und ein Präfix wie "d:" oder keins
            let Some(lt) = buf[..i].iter().rposition(|&b| b == b'<') else { continue };
            let between = &buf[lt + 1..i];
            if between.first() == Some(&b'/') && between[1..].iter().all(|&b| b.is_ascii_alphanumeric() || b == b':' || b == b'_' || b == b'-') {
                self.n += 1;
            }
        }
        let keep = buf.len().min(64);
        self.tail = buf[buf.len() - keep..].to_vec();
    }
}

/// 3xx: Ziel melden statt folgen.
/// Führt `location` zur selben Adresse, nur mit Schrägstrich am Ende? Nie zu einem anderen Server.
fn same_with_slash(url: &str, location: &str) -> bool {
    let Ok(base) = Url::parse(url) else { return false };
    let Ok(to) = base.join(location) else { return false };
    base.origin() == to.origin() && to.query().is_none() && to.path().strip_suffix('/').is_some_and(|p| decode(p) == decode(base.path()))
}

fn redirect_error(r: &reqwest::blocking::Response) -> Option<RemoteError> {
    if !r.status().is_redirection() || r.status().as_u16() == 304 {
        return None;
    }
    let to = r.headers().get("Location").and_then(|v| v.to_str().ok()).unwrap_or("?");
    Some(RemoteError::Server(format!("{} ({}): {to}", tr("The server redirects to another address, use this one"), r.status().as_u16())))
}

/// Lokale Listenzeit zurück nach UTC (wie MDTM).
fn local_to_utc(local: NaiveDateTime) -> NaiveDateTime {
    let epoch = chrono::DateTime::UNIX_EPOCH.naive_utc();
    local - (crate::files::utc_to_local_now_offset(epoch) - epoch)
}

/// Antwort-Zeile fürs Statusfenster: "207 Multi-Status".
fn reply_line(r: &reqwest::blocking::Response) -> String {
    let s = r.status();
    format!("{} {}", s.as_u16(), s.canonical_reason().unwrap_or(""))
}

impl Dav {
    pub fn connect(o: &DavOptions, log: Logger, rejected: Arc<Mutex<Option<TrustRequest>>>) -> Result<Dav, RemoteError> {
        let host = if o.host.contains(':') && !o.host.starts_with('[') { format!("[{}]", o.host) } else { o.host.clone() };
        let mut root = o.root.trim().to_string();
        if !root.starts_with('/') {
            root.insert(0, '/');
        }
        if !root.ends_with('/') {
            root.push('/');
        }
        let scheme = if o.https { "https" } else { "http" };
        let root_enc: String = root.split('/').map(|s| utf8_percent_encode(s, SEGMENT).to_string()).collect::<Vec<_>>().join("/");
        let base = Url::parse(&format!("{scheme}://{host}:{}{root_enc}", o.port)).map_err(|e| RemoteError::Other(format!("{}: {e}", tr("Invalid address"))))?;
        let base_path = decode(base.path());
        // reqwest braucht einen Krypto-Anbieter für rustls, auch ohne HTTPS; ring wie bei FTPS
        // (zweiter Aufruf ist ein Fehler, den es zu überhören gilt)
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut cb = reqwest::blocking::Client::builder()
            .connect_timeout(o.timeout)
            // blocking-reqwest: gilt bis zum Antwort-Kopf und je Lesevorgang im Inhalt
            .timeout(o.timeout)
            // Weiterleitungen nicht folgen: das Ziel umginge den Vertrauensdialog und
            // reqwest ließe die Anmeldung beim Wechsel von Schema oder Host fallen
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Remoteject")
            .local_address(o.bind);
        if o.https {
            let cfg = crate::ftp::rustls_config(&o.host, o.trusted.clone(), rejected)?;
            cb = cb.tls_backend_preconfigured((*cfg).clone());
        }
        cb = match &o.proxy {
            None => cb.no_proxy(),
            Some(p) => {
                use crate::proxy::Kind;
                let enc = |s: &str| utf8_percent_encode(s, SEGMENT).to_string();
                let auth = if p.user.is_empty() { String::new() } else { format!("{}:{}@", enc(&p.user), enc(&p.pass)) };
                let url = match p.kind {
                    Kind::Http => format!("http://{auth}{}:{}", p.host, p.port),
                    Kind::Socks5 => format!("socks5h://{auth}{}:{}", p.host, p.port),
                    Kind::Socks4 => return Err(RemoteError::Other(tr("SOCKS4 proxy is not supported for WebDAV"))),
                };
                cb.proxy(reqwest::Proxy::all(&url).map_err(|e| RemoteError::Other(e.to_string()))?)
            }
        };
        let client = cb.build().map_err(|e| net_error(&e))?;
        log(LogKind::Info, format!("{} {}", tr("Connecting to"), base));
        if !o.https && !o.pass.is_empty() {
            log(LogKind::Info, tr("Without HTTPS the password is sent readable"));
        }
        let mut d = Dav {
            client,
            base,
            base_path,
            user: o.user.clone(),
            pass: o.pass.clone(),
            digest: None,
            translate_f: o.translate_f,
            full_destination: o.full_destination,
            mkcol_no_slash: o.mkcol_no_slash,
            no_props: o.no_props,
            timeout: o.timeout,
            cwd: "/".into(),
            last_raw: String::new(),
            last_redirect: None,
            log,
        };
        match d.propfind("/", "0")? {
            Some(_) => Ok(d),
            None => Err(RemoteError::Server(format!("{} (404)", tr("The start folder was not found on the server")))),
        }
    }

    /// Authorization-Kopf: Digest, sobald der Server ihn verlangt hat, sonst Basic vorab.
    fn auth_header(&mut self, method: &str, url: &str) -> Option<String> {
        if self.user.is_empty() {
            return None;
        }
        if let Some(d) = self.digest.as_mut() {
            let uri = Url::parse(url).map(|u| match u.query() { Some(q) => format!("{}?{q}", u.path()), None => u.path().to_string() }).unwrap_or_else(|_| url.to_string());
            let ctx = digest_auth::AuthContext::new_with_method(self.user.as_str(), self.pass.as_str(), uri, None::<&[u8]>, digest_auth::HttpMethod::from(method.to_string()));
            return d.respond(&ctx).ok().map(|h| h.to_header_string());
        }
        use base64::Engine;
        Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", self.user, self.pass))))
    }

    fn request(&mut self, method: &str, url: &str, headers: &[(&str, String)]) -> reqwest::blocking::RequestBuilder {
        let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut rb = self.client.request(m, url);
        if self.translate_f {
            rb = rb.header("Translate", "f");
        }
        for (k, v) in headers {
            rb = rb.header(*k, v);
        }
        if let Some(a) = self.auth_header(method, url) {
            rb = rb.header("Authorization", a);
        }
        rb
    }

    /// Anfrage mit wiederholbarem Inhalt. Bei 401 mit Digest-Angebot (auch `stale=true`)
    /// einmal neu mit Digest; ein weiterer 401 geht an den Aufrufer.
    fn send(&mut self, method: &str, path_for_log: &str, url: &str, headers: &[(&str, String)], body: Option<&str>) -> Result<reqwest::blocking::Response, RemoteError> {
        (self.log)(LogKind::Command, format!("{method} {path_for_log}"));
        let mut retried = false;
        loop {
            let mut rb = self.request(method, url, headers);
            if let Some(b) = body {
                rb = rb.body(b.to_string());
            }
            let r = rb.send().map_err(|e| net_error(&e))?;
            (self.log)(LogKind::Reply, reply_line(&r));
            self.last_redirect = r.headers().get("Location").and_then(|v| v.to_str().ok()).map(str::to_string);
            if let Some(e) = redirect_error(&r) {
                return Err(e);
            }
            if r.status().as_u16() != 401 || retried || self.user.is_empty() {
                return Ok(r);
            }
            let offer = r
                .headers()
                .get_all("WWW-Authenticate")
                .iter()
                .filter_map(|h| h.to_str().ok())
                .find(|a| a.trim_start().to_ascii_lowercase().starts_with("digest"))
                .map(str::to_string);
            let Some(offer) = offer else { return Ok(r) };
            let stale = offer.to_ascii_lowercase().contains("stale=true");
            if self.digest.is_some() && !stale {
                return Ok(r);
            }
            let _ = r.bytes();
            self.digest = digest_auth::parse(&offer).ok();
            if self.digest.is_none() {
                return Err(status_error(401, Doing::Props));
            }
            retried = true;
        }
    }

    fn url(&self, path: &str) -> String {
        url_for(&self.base, path)
    }

    fn propfind(&mut self, path: &str, depth: &str) -> Result<Option<Vec<(String, FileEntry)>>, RemoteError> {
        let url = self.url(path);
        let h = [("Depth", depth.to_string()), ("Content-Type", r#"text/xml; charset="utf-8""#.to_string())];
        let r = self.send("PROPFIND", path, &url, &h, Some(PROPFIND_BODY))?;
        match r.status().as_u16() {
            404 => return Ok(None),
            207 | 200 => {}
            s => return Err(status_error(s, Doing::Props)),
        }
        // nicht r.text(): dessen Frist gilt für die ganze Antwort, IIS schickt große Listen
        // aber stückweise; Read hat die Frist je Lesevorgang
        // dauert es, meldet das Statusfenster alle zwei Sekunden den Stand
        let mut raw = Vec::new();
        let mut r = r;
        let mut buf = vec![0u8; 64 * 1024];
        let mut count = EntryCount::default();
        let mut next = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            count.feed(&buf[..n]);
            if std::time::Instant::now() >= next {
                (self.log)(LogKind::Info, format!("{} {}", tr("Entries received so far:"), count.n));
                next = std::time::Instant::now() + Duration::from_secs(2);
            }
        }
        let text = String::from_utf8_lossy(&raw).into_owned();
        let v = parse_multistatus(&text, &self.base, &self.base_path).map_err(RemoteError::Other)?;
        self.last_raw = text;
        Ok(Some(v))
    }

    /// Eintrag zu `path` (ohne Ordner-Schrägstrich vergleichen).
    fn info(&mut self, path: &str) -> Result<Option<FileEntry>, RemoteError> {
        let want = resolve("/", path);
        Ok(self.propfind(&want, "0")?.and_then(|v| v.into_iter().find(|(p, _)| resolve("/", p) == want).map(|(_, e)| e)))
    }

    pub fn cd(&mut self, p: &str) -> Result<String, RemoteError> {
        let target = resolve(&self.cwd, p);
        // Ordner mit Schrägstrich abfragen: ohne ihn leiten manche Server (Apache mod_dav) weiter
        let folder = if target == "/" { "/".to_string() } else { format!("{target}/") };
        let found = match self.propfind(&folder, "0")? {
            Some(v) => v.into_iter().find(|(p, _)| resolve("/", p) == target).map(|(_, e)| e),
            None => self.info(&target)?,
        };
        match found {
            Some(e) if e.is_dir || target == "/" => {
                self.cwd = target;
                Ok(self.cwd.clone())
            }
            Some(_) => Err(RemoteError::Server(format!("{target}: {}", tr("Not a folder")))),
            None => Err(status_error(404, Doing::Props)),
        }
    }

    pub fn cdup(&mut self) -> Result<String, RemoteError> {
        let up = parent_of(&self.cwd);
        self.cd(&up)
    }

    pub fn list(&mut self) -> Result<Vec<FileEntry>, RemoteError> {
        let cwd = self.cwd.clone();
        self.list_path(&cwd)
    }

    pub fn list_path(&mut self, p: &str) -> Result<Vec<FileEntry>, RemoteError> {
        let dir = resolve(&self.cwd, p);
        let folder = if dir == "/" { "/".to_string() } else { format!("{dir}/") };
        let all = self.propfind(&folder, "1")?.ok_or_else(|| status_error(404, Doing::Props))?;
        Ok(all.into_iter().filter(|(path, _)| resolve("/", path) != dir).map(|(_, e)| e).collect())
    }

    pub fn raw_listing(&self) -> String {
        self.last_raw.clone()
    }

    pub fn size(&mut self, p: &str) -> Option<u64> {
        let t = resolve(&self.cwd, p);
        self.info(&t).ok().flatten().filter(|e| !e.is_dir).map(|e| e.size)
    }

    /// Änderungszeit in UTC (wie MDTM).
    pub fn mdtm(&mut self, p: &str) -> Option<NaiveDateTime> {
        let t = resolve(&self.cwd, p);
        self.info(&t).ok().flatten()?.modified.map(local_to_utc)
    }

    pub fn mkdir(&mut self, p: &str) -> Result<(), RemoteError> {
        let t = resolve(&self.cwd, p);
        let mut url = self.url(&format!("{t}/"));
        if self.mkcol_no_slash {
            url = url.trim_end_matches('/').to_string();
        }
        let r = self.send("MKCOL", &t, &url, &[], None)?;
        match r.status().as_u16() {
            200 | 201 | 204 => Ok(()),
            s => Err(status_error(s, Doing::Mkcol)),
        }
    }

    /// Datei oder Ordner (samt Inhalt) löschen; schon weg gilt als erledigt.
    pub fn delete(&mut self, p: &str, is_dir: bool) -> Result<(), RemoteError> {
        let t = resolve(&self.cwd, p);
        let url = self.url(&if is_dir { format!("{t}/") } else { t.clone() });
        let r = self.send("DELETE", &t, &url, &[], None)?;
        match r.status().as_u16() {
            200 | 202 | 204 | 404 => Ok(()),
            s => Err(status_error(s, Doing::Delete)),
        }
    }

    pub fn rename(&mut self, a: &str, b: &str) -> Result<(), RemoteError> {
        let (from, to) = (resolve(&self.cwd, a), resolve(&self.cwd, b));
        let dest = self.url(&to);
        let dest = if self.full_destination { dest } else { Url::parse(&dest).map(|u| u.path().to_string()).unwrap_or(dest) };
        let url = self.url(&from);
        let line = format!("{from} -> {to}");
        self.last_redirect = None;
        let r = match self.send("MOVE", &line, &url, &[("Destination", dest.clone()), ("Overwrite", "F".into())], None) {
            // Apache leitet Ordner auf die Adresse mit Schrägstrich am Ende um
            Err(_) if self.last_redirect.take().is_some_and(|l| same_with_slash(&url, &l)) => self.send("MOVE", &line, &format!("{url}/"), &[("Destination", format!("{dest}/")), ("Overwrite", "F".into())], None)?,
            r => r?,
        };
        match r.status().as_u16() {
            200 | 201 | 204 => Ok(()),
            s => Err(status_error(s, Doing::Move)),
        }
    }

    /// Änderungszeit setzen (PROPPATCH). Abgelehnt ist nur ein Hinweis im Statusfenster.
    pub fn set_mtime(&mut self, p: &str, t: std::time::SystemTime) {
        if self.no_props {
            return;
        }
        let path = resolve(&self.cwd, p);
        let url = self.url(&path);
        let body = proppatch_body(t);
        let ok = self
            .send("PROPPATCH", &path, &url, &[("Content-Type", r#"text/xml; charset="utf-8""#.to_string())], Some(&body))
            .map(|r| {
                let s = r.status().as_u16();
                let text = r.text().unwrap_or_default();
                s == 200 || s == 204 || (s == 207 && proppatch_ok(&text))
            })
            .unwrap_or(false);
        if !ok {
            (self.log)(LogKind::Info, format!("{}: {path}", tr("The server did not take over the file time")));
        }
    }

    pub fn download(&mut self, remote: &str, local: &std::path::Path, resume_from: u64, limit_kbs: u64, abort: &Abort, progress: &mut dyn FnMut(u64)) -> Result<(), RemoteError> {
        let path = resolve(&self.cwd, remote);
        let url = self.url(&path);
        let mut h = Vec::new();
        if resume_from > 0 {
            h.push(("Range", format!("bytes={resume_from}-")));
        }
        let mut r = self.send("GET", &path, &url, &h, None)?;
        let mut skip = 0u64;
        match r.status().as_u16() {
            206 => {
                let cr = r.headers().get("Content-Range").and_then(|v| v.to_str().ok()).unwrap_or("");
                if !cr.starts_with(&format!("bytes {resume_from}-")) {
                    return Err(RemoteError::Other(tr("Unexpected Content-Range, resuming is not possible")));
                }
            }
            200 => skip = resume_from,
            s => return Err(status_error(s, Doing::Download)),
        }
        let mtime = r.headers().get("Last-Modified").and_then(|v| v.to_str().ok()).and_then(|v| httpdate::parse_http_date(v).ok());
        if skip > 0 {
            std::io::copy(&mut (&mut r).take(skip), &mut std::io::sink())?;
        }
        let mut out = if resume_from > 0 { std::fs::OpenOptions::new().append(true).open(local)? } else { std::fs::File::create(local)? };
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = resume_from;
        let mut throttle = crate::ftp::Throttle::new(limit_kbs);
        loop {
            if abort.is_set() {
                return Err(RemoteError::Aborted);
            }
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            std::io::Write::write_all(&mut out, &buf[..n])?;
            done += n as u64;
            progress(done);
            throttle.wait(n);
        }
        // Zeit wie in der Liste (Win32LastModifiedTime vor getlastmodified); Last-Modified
        // nur, wenn der Server keine liefert
        let listed = self.info(&path).ok().flatten().and_then(|e| e.modified).map(local_to_utc);
        if let Some(t) = listed.or_else(|| mtime.map(|t| chrono::DateTime::<chrono::Utc>::from(t).naive_utc())) {
            crate::ftp::set_file_time(&out, t);
        }
        Ok(())
    }

    /// Hochladen mit PUT. Der Inhalt wird gestreamt und lässt sich nicht für eine weitere
    /// Anmelderunde wiederholen; deshalb vorher Digest aushandeln, falls nötig.
    pub fn upload(&mut self, local: &std::path::Path, remote: &str, limit_kbs: u64, abort: &Abort, progress: &mut dyn FnMut(u64)) -> Result<(), RemoteError> {
        let path = resolve(&self.cwd, remote);
        if self.digest.is_none() && !self.user.is_empty() {
            let _ = self.propfind(&parent_of(&path), "0");
        }
        let file = std::fs::File::open(local)?;
        let len = file.metadata()?.len();
        let mtime = file.metadata()?.modified().ok();
        let sent = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let reader = Upload { file, abort: abort.clone(), throttle: crate::ftp::Throttle::new(limit_kbs), sent: sent.clone() };
        let url = self.url(&path);
        (self.log)(LogKind::Command, format!("PUT {path}"));
        let rb = self.request("PUT", &url, &[("Content-Type", "application/octet-stream".into())]).body(reqwest::blocking::Body::sized(reader, len));
        // Die Frist des Clients umfasst beim PUT den ganzen Upload; deshalb hier lang und
        // eigene Überwachung: kein Fortschritt für `timeout` heißt aufgeben. Der Thread wird bei
        // Abbruch oder Stillstand zurückgelassen, er endet mit der Verbindung.
        let rb = rb.timeout(Duration::from_secs(7 * 24 * 3600));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(rb.send());
        });
        let mut last = (0u64, std::time::Instant::now());
        let r = loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => break r,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(RemoteError::Other("PUT".into())),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            if abort.is_set() {
                return Err(RemoteError::Aborted);
            }
            let n = sent.load(std::sync::atomic::Ordering::Relaxed);
            progress(n);
            if n != last.0 {
                last = (n, std::time::Instant::now());
            } else if last.1.elapsed() >= self.timeout {
                return Err(RemoteError::Other(format!("{}: PUT {path}", tr("Timeout"))));
            }
        };
        progress(sent.load(std::sync::atomic::Ordering::Relaxed));
        let r = match r {
            Err(_) if abort.is_set() => return Err(RemoteError::Aborted),
            r => r.map_err(|e| net_error(&e))?,
        };
        (self.log)(LogKind::Reply, reply_line(&r));
        if let Some(e) = redirect_error(&r) {
            return Err(e);
        }
        match r.status().as_u16() {
            200 | 201 | 204 => {}
            s => return Err(status_error(s, Doing::Upload)),
        }
        if let Some(t) = mtime {
            self.set_mtime(&path, t);
        }
        Ok(())
    }
}

/// Inhalt für PUT: liest die Datei, zählt mit, bremst und bricht ab.
struct Upload {
    file: std::fs::File,
    abort: Abort,
    throttle: crate::ftp::Throttle,
    sent: Arc<std::sync::atomic::AtomicU64>,
}

impl Read for Upload {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.abort.is_set() {
            return Err(std::io::Error::other("aborted"));
        }
        let n = self.file.read(buf)?;
        self.sent.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        self.throttle.wait(n);
        Ok(n)
    }
}

/// Kleiner WebDAV-Testserver für die Tests hier und in remote.rs.
#[cfg(any(test, feature = "testsrv"))]
pub mod testsrv {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Debug, Default)]
    pub struct Req {
        pub method: String,
        pub path: String,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    impl Req {
        pub fn header(&self, k: &str) -> Option<&str> {
            self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
        }
    }

    pub struct Resp {
        pub status: u16,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    pub fn resp(status: u16, body: impl Into<Vec<u8>>) -> Resp {
        Resp { status, headers: Vec::new(), body: body.into() }
    }

    pub type Handler = Arc<dyn Fn(&Req, usize) -> Resp + Send + Sync>;

    /// Server auf 127.0.0.1; `handler` bekommt jede Anfrage samt laufender Nummer. Alle
    /// Anfragen landen in der zurückgegebenen Liste.
    pub fn server(handler: Handler) -> (u16, Arc<Mutex<Vec<Req>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (h, seen) = (handler.clone(), s2.clone());
                std::thread::spawn(move || {
                    let mut w = c.try_clone().unwrap();
                    let mut r = BufReader::new(c);
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut it = line.split_whitespace();
                        let mut q = Req { method: it.next().unwrap_or("").into(), path: it.next().unwrap_or("").into(), ..Req::default() };
                        loop {
                            let mut hl = String::new();
                            if r.read_line(&mut hl).unwrap_or(0) == 0 {
                                return;
                            }
                            let hl = hl.trim_end();
                            if hl.is_empty() {
                                break;
                            }
                            if let Some((k, v)) = hl.split_once(':') {
                                q.headers.push((k.trim().into(), v.trim().into()));
                            }
                        }
                        let n: usize = q.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
                        q.body = vec![0; n];
                        if r.read_exact(&mut q.body).is_err() {
                            return;
                        }
                        let k = {
                            let mut s = seen.lock().unwrap();
                            s.push(q.clone());
                            s.len()
                        };
                        let a = h(&q, k);
                        let mut out = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\n", a.status, a.body.len());
                        // Testkopf X-Drip-Ms: Inhalt in zehn Stücken mit dieser Pause senden
                        let drip = a.headers.iter().find(|(k, _)| k == "X-Drip-Ms").and_then(|(_, v)| v.parse::<u64>().ok());
                        for (k, v) in a.headers.iter().filter(|(k, _)| k != "X-Drip-Ms") {
                            out.push_str(&format!("{k}: {v}\r\n"));
                        }
                        out.push_str("\r\n");
                        if w.write_all(out.as_bytes()).is_err() {
                            return;
                        }
                        let step = match drip {
                            Some(_) => a.body.len().div_ceil(10).max(1),
                            None => a.body.len().max(1),
                        };
                        for part in a.body.chunks(step) {
                            if let Some(ms) = drip {
                                std::thread::sleep(std::time::Duration::from_millis(ms));
                            }
                            if w.write_all(part).and_then(|_| w.flush()).is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        (port, seen)
    }

    pub fn ms(entries: &[(&str, bool, usize)]) -> String {
        let mut x = String::from(r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:">"#);
        for (href, dir, len) in entries {
            let rt = if *dir { "<d:resourcetype><d:collection/></d:resourcetype>" } else { "<d:resourcetype/>" };
            x.push_str(&format!("<d:response><d:href>{href}</d:href><d:propstat><d:prop>{rt}<d:getcontentlength>{len}</d:getcontentlength><d:getlastmodified>Mon, 16 Nov 2026 10:00:00 GMT</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"));
        }
        x.push_str("</d:multistatus>");
        x
    }

    /// Ordner /dav/ mit a.txt ("hallo welt") und Unter/.
    pub fn standard(q: &Req) -> Resp {
        match (q.method.as_str(), q.path.as_str()) {
            ("PROPFIND", "/dav/") if q.header("Depth") == Some("0") => resp(207, ms(&[("/dav/", true, 0)])),
            ("PROPFIND", "/dav/") => resp(207, ms(&[("/dav/", true, 0), ("/dav/a.txt", false, 10), ("/dav/Unter/", true, 0)])),
            ("PROPFIND", "/dav/a.txt") => resp(207, ms(&[("/dav/a.txt", false, 10)])),
            ("PROPFIND", "/dav/Unter/") => resp(207, ms(&[("/dav/Unter/", true, 0)])),
            ("PROPFIND", _) => resp(404, ""),
            ("GET", "/dav/a.txt") => resp(200, "hallo welt"),
            ("PUT", _) | ("MKCOL", _) | ("MOVE", _) => resp(201, ""),
            ("DELETE", _) => resp(204, ""),
            ("PROPPATCH", _) => resp(207, r#"<d:multistatus xmlns:d="DAV:"><d:response><d:propstat><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#),
            _ => resp(405, ""),
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use url::Url;

    #[test]
    fn urls_encode_each_segment() {
        let b = Url::parse("https://cloud.example.de/remote.php/dav/files/pat/").unwrap();
        assert_eq!(url_for(&b, "/Größe und Leer/a+b.txt"), "https://cloud.example.de/remote.php/dav/files/pat/Gr%C3%B6%C3%9Fe%20und%20Leer/a%2Bb.txt");
        assert_eq!(url_for(&b, "/Ordner/"), "https://cloud.example.de/remote.php/dav/files/pat/Ordner/");
        assert_eq!(url_for(&b, "/"), "https://cloud.example.de/remote.php/dav/files/pat/");
        assert_eq!(url_for(&b, ""), "https://cloud.example.de/remote.php/dav/files/pat/");
    }

    #[test]
    fn hrefs_come_back_as_paths() {
        let b = Url::parse("https://h/remote.php/dav/files/pat/").unwrap();
        let bp = "/remote.php/dav/files/pat/";
        assert_eq!(href_to_path(&b, bp, "/remote.php/dav/files/pat/Gr%C3%B6%C3%9Fe/").as_deref(), Some("/Größe/"));
        assert_eq!(href_to_path(&b, bp, "https://h/remote.php/dav/files/pat/a.txt").as_deref(), Some("/a.txt"));
        assert_eq!(href_to_path(&b, bp, "/remote.php/dav/files/pat").as_deref(), Some("/"));
        assert_eq!(href_to_path(&b, bp, "/remote.php/dav/files/pat/").as_deref(), Some("/"));
        assert_eq!(href_to_path(&b, bp, "/anderswo/x"), None);
        assert_eq!(href_to_path(&b, bp, "a%20b.txt").as_deref(), Some("/a b.txt"), "relativ zur Wurzel");
    }

    const LISTE: &str = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:z="urn:schemas-microsoft-com:">
 <d:response><d:href>/dav/Ordner/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
 </d:response>
 <d:response><d:href>/dav/Ordner/Unter/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype><d:getlastmodified>Mon, 16 Nov 2026 10:00:00 GMT</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
 </d:response>
 <d:response><d:href>https://h/dav/Ordner/b%C3%A4r.txt</d:href>
  <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>12</d:getcontentlength><d:getlastmodified>Mon, 16 Nov 2026 10:00:00 GMT</d:getlastmodified>
   <z:Win32LastModifiedTime>Sun, 15 Nov 2026 08:30:00 GMT</z:Win32LastModifiedTime></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  <d:propstat><d:prop><d:getcontenttype/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat>
 </d:response>
</d:multistatus>"#;

    #[test]
    fn multistatus_gives_folders_files_and_times() {
        let b = Url::parse("https://h/dav/").unwrap();
        let v = parse_multistatus(LISTE, &b, "/dav/").unwrap();
        let paths: Vec<&str> = v.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, ["/Ordner/", "/Ordner/Unter/", "/Ordner/bär.txt"]);
        let (_, unter) = &v[1];
        assert!(unter.is_dir && unter.size == 0 && unter.name == "Unter");
        let (_, f) = &v[2];
        assert_eq!((f.name.as_str(), f.is_dir, f.size), ("bär.txt", false, 12));
        let utc = chrono::NaiveDate::from_ymd_opt(2026, 11, 15).unwrap().and_hms_opt(8, 30, 0).unwrap();
        assert_eq!(f.modified, Some(crate::files::utc_to_local_now_offset(utc)), "Win32-Zeit hat Vorrang");
        assert!(parse_multistatus("<kein/>", &b, "/dav/").is_err());
        assert!(parse_multistatus("kaputt", &b, "/dav/").is_err());
    }

    #[test]
    fn proppatch_body_and_time() {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        assert_eq!(
            proppatch_body(t),
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" ?>"#,
                r#"<D:propertyupdate xmlns:D="DAV:" xmlns:Z="urn:schemas-microsoft-com:"><D:set><D:prop>"#,
                "<Z:Win32LastModifiedTime>Tue, 14 Nov 2023 22:13:20 GMT</Z:Win32LastModifiedTime>",
                "</D:prop></D:set></D:propertyupdate>"
            )
        );
        assert!(proppatch_ok(r#"<D:multistatus xmlns:D="DAV:"><D:response><D:propstat><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#));
        assert!(!proppatch_ok(r#"<D:multistatus xmlns:D="DAV:"><D:response><D:propstat><D:status>HTTP/1.1 403 Forbidden</D:status></D:propstat></D:response></D:multistatus>"#));
    }

    use testsrv::*;
    use std::sync::{Arc, Mutex};

    fn opts(port: u16) -> DavOptions {
        DavOptions {
            host: "127.0.0.1".into(),
            port,
            https: false,
            root: "/dav/".into(),
            user: "pat".into(),
            pass: "Geheim!23".into(),
            timeout: std::time::Duration::from_secs(5),
            trusted: Vec::new(),
            proxy: None,
            bind: None,
            translate_f: true,
            full_destination: true,
            mkcol_no_slash: true,
            no_props: false,
        }
    }

    fn collect_log() -> (crate::remote::Logger, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let l2 = lines.clone();
        (Arc::new(move |_, t: String| l2.lock().unwrap().push(t)), lines)
    }

    fn tmpdir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("transfer-dav-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn quick(port: u16) -> DavOptions {
        DavOptions { timeout: std::time::Duration::from_secs(1), ..opts(port) }
    }

    #[test]
    fn download_gives_up_when_the_server_stalls() {
        let (port, _) = server(Arc::new(|q, _| {
            if q.method == "GET" {
                std::thread::sleep(std::time::Duration::from_secs(20));
            }
            standard(q)
        }));
        let (log, _) = collect_log();
        let mut d = Dav::connect(&quick(port), log, Arc::new(Mutex::new(None))).unwrap();
        let dir = tmpdir("stall-get");
        let t0 = std::time::Instant::now();
        let r = d.download("/a.txt", &dir.join("a.txt"), 0, 0, &crate::remote::Abort::default(), &mut |_| {});
        assert!(r.is_err());
        assert!(t0.elapsed() < std::time::Duration::from_secs(8), "{:?}", t0.elapsed());
    }

    #[test]
    fn upload_gives_up_when_the_server_stalls_and_abort_is_immediate() {
        let (port, _) = server(Arc::new(|q, _| {
            if q.method == "PUT" {
                std::thread::sleep(std::time::Duration::from_secs(20));
            }
            standard(q)
        }));
        let (log, _) = collect_log();
        let mut d = Dav::connect(&quick(port), log, Arc::new(Mutex::new(None))).unwrap();
        let dir = tmpdir("stall-put");
        std::fs::write(dir.join("x.txt"), "inhalt").unwrap();
        let t0 = std::time::Instant::now();
        let r = d.upload(&dir.join("x.txt"), "/x.txt", 0, &crate::remote::Abort::default(), &mut |_| {});
        assert!(r.is_err());
        assert!(t0.elapsed() < std::time::Duration::from_secs(8), "{:?}", t0.elapsed());
        // Abbrechen wartet nicht auf den Server
        let abort = crate::remote::Abort::default();
        let a2 = abort.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            a2.set();
        });
        let mut d = Dav::connect(&DavOptions { timeout: std::time::Duration::from_secs(30), ..opts(port) }, collect_log().0, Arc::new(Mutex::new(None))).unwrap();
        let t0 = std::time::Instant::now();
        assert!(matches!(d.upload(&dir.join("x.txt"), "/x.txt", 0, &abort, &mut |_| {}), Err(RemoteError::Aborted)));
        assert!(t0.elapsed() < std::time::Duration::from_secs(3), "{:?}", t0.elapsed());
    }

    #[test]
    fn a_slowly_streamed_listing_is_not_cut_off() {
        // IIS schickt große Listen stückweise; insgesamt länger als die Frist, jede Pause kürzer
        let (port, _) = server(Arc::new(|q, _| {
            let mut a = standard(q);
            if q.method == "PROPFIND" && q.header("Depth") == Some("1") {
                a.headers.push(("X-Drip-Ms".into(), "300".into()));
            }
            a
        }));
        let (log, lines) = collect_log();
        let mut d = Dav::connect(&quick(port), log, Arc::new(Mutex::new(None))).unwrap();
        let names: Vec<String> = d.list().unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["a.txt", "Unter"]);
        // dauert die Liste, meldet das Statusfenster zwischendurch den Stand
        let head = tr("Entries received so far:");
        assert!(lines.lock().unwrap().iter().any(|l| l.starts_with(&head)), "{:?}", lines.lock().unwrap());
    }

    #[test]
    fn listing_entries_are_counted_across_pieces() {
        let x = ms(&[("/dav/", true, 0), ("/dav/a.txt", false, 10), ("/dav/b.txt", false, 3)]);
        let mut c = EntryCount::default();
        for part in x.as_bytes().chunks(7) {
            c.feed(part);
        }
        assert_eq!(c.n, 3);
    }

    #[test]
    fn redirects_are_reported_not_followed() {
        let (port, seen) = server(Arc::new(move |q, _| match q.path.as_str() {
            "/dav/" => Resp { status: 301, headers: vec![("Location".into(), "https://nas.example/dav/".into())], body: Vec::new() },
            _ => standard(q),
        }));
        let (log, _) = collect_log();
        let e = Dav::connect(&opts(port), log, Arc::new(Mutex::new(None))).err().expect("Fehler erwartet");
        assert!(e.to_string().contains("https://nas.example/dav/"), "{e}");
        assert_eq!(seen.lock().unwrap().len(), 1, "nicht gefolgt");
    }

    #[test]
    fn download_takes_the_file_time_the_list_shows() {
        let win32 = r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:z="urn:schemas-microsoft-com:"><d:response><d:href>/dav/b.txt</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>3</d:getcontentlength><d:getlastmodified>Mon, 16 Nov 2026 10:00:00 GMT</d:getlastmodified><z:Win32LastModifiedTime>Sun, 15 Nov 2026 08:30:00 GMT</z:Win32LastModifiedTime></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        let (port, _) = server(Arc::new(move |q, _| match (q.method.as_str(), q.path.as_str()) {
            ("PROPFIND", "/dav/b.txt") => resp(207, win32),
            ("GET", "/dav/b.txt") => Resp { status: 200, headers: vec![("Last-Modified".into(), "Mon, 16 Nov 2026 10:00:00 GMT".into())], body: b"abc".to_vec() },
            _ => standard(q),
        }));
        let (log, _) = collect_log();
        let mut d = Dav::connect(&opts(port), log, Arc::new(Mutex::new(None))).unwrap();
        let dir = tmpdir("mtime");
        d.download("/b.txt", &dir.join("b.txt"), 0, 0, &crate::remote::Abort::default(), &mut |_| {}).unwrap();
        let m = std::fs::metadata(dir.join("b.txt")).unwrap().modified().unwrap();
        let want = std::time::UNIX_EPOCH + std::time::Duration::from_secs(chrono::NaiveDate::from_ymd_opt(2026, 11, 15).unwrap().and_hms_opt(8, 30, 0).unwrap().and_utc().timestamp() as u64);
        assert_eq!(m, want, "Win32-Zeit wie in der Liste, nicht Last-Modified");
    }

    #[test]
    fn connect_lists_and_transfers_over_http() {
        let (port, seen) = server(Arc::new(|q, _| standard(q)));
        let (log, _) = collect_log();
        let mut d = Dav::connect(&opts(port), log, Arc::new(Mutex::new(None))).unwrap();
        assert!(seen.lock().unwrap()[0].header("Authorization").is_some_and(|a| a.starts_with("Basic ")), "Basic vorab");
        let names: Vec<String> = d.list().unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["a.txt", "Unter"], "der Ordner selbst fehlt");
        assert_eq!(d.cd("Unter").unwrap(), "/Unter");
        assert_eq!(d.cdup().unwrap(), "/");
        assert_eq!(d.size("/a.txt"), Some(10));
        let dir = tmpdir("xfer");
        let abort = crate::remote::Abort::default();
        d.download("/a.txt", &dir.join("a.txt"), 0, 0, &abort, &mut |_| {}).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "hallo welt");
        std::fs::write(dir.join("neu.txt"), "neuer inhalt").unwrap();
        let mut last = 0;
        d.upload(&dir.join("neu.txt"), "/neu.txt", 0, &abort, &mut |n| last = n).unwrap();
        assert_eq!(last, 12);
        d.mkdir("/Neu").unwrap();
        d.delete("/neu.txt", false).unwrap();
        let s = seen.lock().unwrap();
        let put = s.iter().find(|q| q.method == "PUT").unwrap();
        assert_eq!((put.path.as_str(), put.body.as_slice()), ("/dav/neu.txt", b"neuer inhalt".as_slice()));
        assert!(s.iter().any(|q| q.method == "MKCOL" && q.path == "/dav/Neu"), "ohne Schrägstrich am Ende");
        assert!(s.iter().any(|q| q.method == "PROPPATCH" && q.path == "/dav/neu.txt"), "Zeitstempel nach dem Upload");
        assert!(s.iter().all(|q| q.header("Translate") == Some("f")));
    }

    #[test]
    fn digest_after_401_and_again_after_stale() {
        // verlangt Digest; die fünfte Anfrage bekommt einmal stale=true
        let (port, seen) = server(Arc::new(|q, k| {
            let auth = q.header("Authorization").unwrap_or("");
            let challenge = |stale: bool| Resp {
                status: 401,
                headers: vec![("WWW-Authenticate".into(), format!(r#"Digest realm="r", nonce="n{k}", qop="auth", algorithm=MD5{}"#, if stale { ", stale=true" } else { "" }))],
                body: Vec::new(),
            };
            if !auth.starts_with("Digest ") || !auth.contains(r#"username="pat""#) {
                return challenge(false);
            }
            if k == 5 {
                return challenge(true);
            }
            standard(q)
        }));
        let (log, _) = collect_log();
        let mut d = Dav::connect(&opts(port), log, Arc::new(Mutex::new(None))).unwrap();
        for _ in 0..3 {
            d.list().unwrap();
        }
        assert!(seen.lock().unwrap().len() >= 6);
        let mut bad = opts(port);
        bad.user = "jemand".into();
        let (log, _) = collect_log();
        assert!(matches!(Dav::connect(&bad, log, Arc::new(Mutex::new(None))), Err(RemoteError::Login(_))));
    }

    #[test]
    fn range_answered_with_200_skips_the_start() {
        let (port, seen) = server(Arc::new(|q, _| if q.method == "GET" { resp(200, "0123456789") } else { standard(q) }));
        let (log, _) = collect_log();
        let mut d = Dav::connect(&opts(port), log, Arc::new(Mutex::new(None))).unwrap();
        let dir = tmpdir("range");
        std::fs::write(dir.join("a.txt"), "0123").unwrap();
        d.download("/a.txt", &dir.join("a.txt"), 4, 0, &crate::remote::Abort::default(), &mut |_| {}).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "0123456789");
        assert_eq!(seen.lock().unwrap().iter().find(|q| q.method == "GET").unwrap().header("Range"), Some("bytes=4-"));
    }

    #[test]
    fn abort_during_download_reports_aborted() {
        let (port, _) = server(Arc::new(|q, _| if q.method == "GET" { resp(200, vec![b'x'; 4 * 1024 * 1024]) } else { standard(q) }));
        let (log, _) = collect_log();
        let mut d = Dav::connect(&opts(port), log, Arc::new(Mutex::new(None))).unwrap();
        let dir = tmpdir("abort");
        let abort = crate::remote::Abort::default();
        let a2 = abort.clone();
        let r = d.download("/a.txt", &dir.join("a.txt"), 0, 0, &abort, &mut |_| a2.set());
        assert!(matches!(r, Err(RemoteError::Aborted)), "{r:?}");
        abort.clear();
        assert!(d.list().is_ok(), "Verbindung danach weiter nutzbar");
    }

    #[test]
    fn rename_sends_move_with_destination_and_overwrite_f() {
        let (port, seen) = server(Arc::new(|q, _| standard(q)));
        let (log, _) = collect_log();
        let mut d = Dav::connect(&opts(port), log, Arc::new(Mutex::new(None))).unwrap();
        d.rename("/a.txt", "/Unter/b ä.txt").unwrap();
        let s = seen.lock().unwrap();
        let m = s.iter().find(|q| q.method == "MOVE").unwrap();
        assert_eq!(m.path, "/dav/a.txt");
        assert_eq!(m.header("Destination"), Some(format!("http://127.0.0.1:{port}/dav/Unter/b%20%C3%A4.txt").as_str()));
        assert_eq!(m.header("Overwrite"), Some("F"));
    }

    /// Apache: MOVE auf einen Ordner ohne Schrägstrich am Ende gibt 301 auf dieselbe Adresse mit
    #[test]
    fn folder_rename_follows_only_the_trailing_slash() {
        let (port, seen) = server(Arc::new(|q, _| match (q.method.as_str(), q.path.as_str()) {
            ("MOVE", "/dav/B%C3%BCro") => Resp { status: 301, headers: vec![("Location".into(), "/dav/B%c3%bcro/".into())], body: Vec::new() },
            ("MOVE", "/dav/weg") => Resp { status: 301, headers: vec![("Location".into(), "https://nas.example/dav/weg/".into())], body: Vec::new() },
            _ => standard(q),
        }));
        let (log, _) = collect_log();
        let mut d = Dav::connect(&opts(port), log, Arc::new(Mutex::new(None))).unwrap();
        d.rename("/Büro", "/Neu").unwrap();
        assert!(d.rename("/weg", "/Neu").is_err());
        let s = seen.lock().unwrap();
        let m: Vec<_> = s.iter().filter(|q| q.method == "MOVE").map(|q| (q.path.clone(), q.header("Destination").unwrap().to_string())).collect();
        assert_eq!(m.len(), 3, "zu einem anderen Server geht nichts: {m:?}");
        assert_eq!(m[1], ("/dav/B%C3%BCro/".into(), format!("http://127.0.0.1:{port}/dav/Neu/")));
    }

    #[test]
    fn log_never_contains_the_password() {
        let (port, _) = server(Arc::new(|q, _| standard(q)));
        let (log, lines) = collect_log();
        let mut d = Dav::connect(&opts(port), log, Arc::new(Mutex::new(None))).unwrap();
        d.list().unwrap();
        let all = lines.lock().unwrap().join("\n");
        assert!(all.contains("PROPFIND"), "{all}");
        assert!(!all.contains("Geheim!23") && !all.contains("Authorization") && !all.contains("Basic "), "{all}");
    }

    #[test]
    fn status_codes_become_remote_errors() {
        assert!(matches!(status_error(401, Doing::Props), RemoteError::Login(_)));
        let e = status_error(507, Doing::Upload).to_string();
        assert!(e.contains("507"), "{e}");
    }
}
