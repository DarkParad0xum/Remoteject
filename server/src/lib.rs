//! Sync-Server von Remoteject (`remoteject-server`): hält Datenbanken zentral, prüft jede Änderung
//! und hebt frühere Fassungen auf. Die Inhalte bleiben Ende-zu-Ende verschlüsselt, der Server
//! selbst kann sie nicht lesen.
//!
//! Was der Client davon spiegelt: die signierte Anmeldung `rdpm-auth|{db}|{nonce}`, die Kennung `rdpm-server` und der
//! OTP-Schlüssel `otp_key` in `/api/health`, der Fingerabdruck `cert_fingerprint` und die
//! OTP-Formeln in `otp`.

pub mod conf;
pub mod client;
pub mod edition;
mod files;
pub mod home;
pub mod i18n;
#[cfg(windows)]
pub mod instance;
pub mod otp;
pub mod owner;
mod tls;
pub mod verify;
mod versions;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::RngCore;
use serde_json::json;
use tiny_http::{Header, Method, Request, Response, Server};

use crate::i18n::{t, tf};

pub use verify::Res;

/// Standardadresse (`REMOTEJECT_LISTEN`).
pub const DEFAULT_LISTEN: &str = "0.0.0.0:8444";
/// Name im selbst signierten Zertifikat (`REMOTEJECT_HOSTNAME`), dazu immer `localhost`.
pub const DEFAULT_HOSTNAME: &str = "remoteject";
/// Aufbewahrte Fassungen je Datenbank (`REMOTEJECT_KEEP`).
pub const DEFAULT_KEEP: usize = 50;
/// Gleichzeitige Verbindungen je IP-Adresse (`REMOTEJECT_PER_IP`): genug für einen Terminalserver oder
/// ein Büro hinter einer gemeinsamen Adresse.
pub const DEFAULT_PER_IP: usize = 100;
/// Mehr lässt sich nicht einstellen: jede Verbindung kostet Threads und Speicher.
pub const MAX_PER_IP: usize = 1000;
/// Größte Datenbank beim Hochladen in MB (`REMOTEJECT_MAX_UPLOAD_MB`): sie liegt dabei im Speicher.
/// `mem_limit` in den Compose-Dateien ist darauf abgestimmt.
pub const DEFAULT_MAX_UPLOAD_MB: u64 = 128;
/// Mehr lässt sich nicht einstellen, auch die Programme holen kaum mehr (`MAX_RESPONSE` in src/server/http.rs).
pub const MAX_UPLOAD_MB: u64 = 512;
/// Ein eigener Einrichtungscode sollte mindestens so lang sein.
pub const INIT_TOKEN_LEN: usize = 16;

pub enum Tls {
    /// Nur HTTP, etwa hinter einem Reverse-Proxy mit eigenem Zertifikat.
    Off,
    /// Selbst signiertes Zertifikat, wird beim ersten Start erzeugt und im Datenordner abgelegt.
    Auto,
    /// Eigenes Zertifikat (PEM-Dateien).
    Files { cert: PathBuf, key: PathBuf },
}

pub struct Config {
    pub data_dir: PathBuf,
    pub listen: String,
    pub tls: Tls,
    /// Einrichtungscode: berechtigt zum Anlegen und Hochladen neuer Datenbanken.
    pub init_token: String,
    /// Wie viele der neuesten früheren Fassungen je Datenbank immer bleiben (dazu die gestaffelten
    /// älteren, siehe `versions`); 0 hebt keine auf.
    pub keep_versions: usize,
    /// Gleichzeitige Verbindungen je IP-Adresse (nur mit eigenem TLS).
    pub per_ip: usize,
    /// Name im selbst signierten Zertifikat (bei `Tls::Auto`, nur beim ersten Start).
    pub hostname: String,
    /// Vertraute Reverse-Proxys, IP oder Netz (etwa `172.16.0.0/12`): nur deren
    /// X-Forwarded-For zählt.
    pub trusted_proxy: Vec<String>,
    /// Ordner mit den Programmdateien, die angemeldete Programme als Update holen (`client`)
    pub client_dir: Option<PathBuf>,
}

/// So beginnen die Namen der Einstellungen.
pub const PREFIX: &str = "REMOTEJECT_";

/// Umgebungsvariable `k`, ohne sie die unter dem früheren Namen (`edition::FORMER_PREFIX`). Leere zählen als
/// nicht gesetzt.
pub fn var(k: &str) -> Option<String> {
    with_former(k, |k| std::env::var(k).ok())
}

pub fn with_former(k: &str, get: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = |k: &str| get(k).filter(|v| !v.trim().is_empty());
    set(k).or_else(|| set(&format!("{}{}", edition::FORMER_PREFIX?, k.strip_prefix(PREFIX)?)))
}

/// Hinweis auf Einstellungen unter dem früheren Namen.
pub fn former_names(names: impl Iterator<Item = String>) -> Option<String> {
    let mut old: Vec<String> = names.filter(|n| edition::FORMER_PREFIX.is_some_and(|p| n.starts_with(p))).collect();
    old.sort();
    (!old.is_empty()).then(|| {
        tf(
            "{} gelten weiter, die Namen beginnen jetzt aber mit {}. Bitte bei Gelegenheit umstellen.",
            "{} still apply, but the names now start with {}. Please change them when convenient.",
            &[&old.join(", "), PREFIX],
        )
    })
}

impl Config {
    /// Einstellungen aus den Umgebungsvariablen `REMOTEJECT_*`; leere Werte zählen als nicht gesetzt.
    /// Den Einrichtungscode setzt danach `init_token`, weil der eine Datei anlegen kann.
    pub fn from_env() -> Config {
        Self::from_vars(var)
    }

    /// Wie `from_env`, die Werte liefert `var`.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Config {
        let get = |k: &str, d: &str| var(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).unwrap_or_else(|| d.to_string());
        let tls = match get("REMOTEJECT_TLS", "auto").to_lowercase().as_str() {
            "off" | "http" => Tls::Off,
            "files" => Tls::Files { cert: PathBuf::from(get("REMOTEJECT_TLS_CERT", "cert.pem")), key: PathBuf::from(get("REMOTEJECT_TLS_KEY", "key.pem")) },
            _ => Tls::Auto,
        };
        Config {
            data_dir: PathBuf::from(get("REMOTEJECT_DATA", "data")),
            listen: get("REMOTEJECT_LISTEN", DEFAULT_LISTEN),
            tls,
            init_token: String::new(),
            keep_versions: get("REMOTEJECT_KEEP", "").parse().unwrap_or(DEFAULT_KEEP),
            per_ip: get("REMOTEJECT_PER_IP", "").parse().ok().filter(|n| (1..=MAX_PER_IP).contains(n)).unwrap_or(DEFAULT_PER_IP),
            hostname: get("REMOTEJECT_HOSTNAME", DEFAULT_HOSTNAME),
            trusted_proxy: get("REMOTEJECT_TRUSTED_PROXY", "").split(',').map(str::trim).filter(|p| !p.is_empty()).map(String::from).collect(),
            client_dir: Some(get("REMOTEJECT_CLIENT", "")).filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| Some(std::env::current_exe().ok()?.parent()?.join("client"))),
        }
    }

    /// Größter Upload in Bytes aus `REMOTEJECT_MAX_UPLOAD_MB`, für `start_with`.
    pub fn max_upload(var: impl Fn(&str) -> Option<String>) -> u64 {
        var("REMOTEJECT_MAX_UPLOAD_MB").and_then(|v| v.trim().parse().ok()).filter(|n| (1..=MAX_UPLOAD_MB).contains(n)).unwrap_or(DEFAULT_MAX_UPLOAD_MB) << 20
    }

    /// Werte, mit denen der Server nichts anfangen kann und für die er etwas anderes nimmt: für das
    /// Log beim Start, sonst sucht man lange, warum eine Einstellung nicht wirkt.
    pub fn notes(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
        let get = |k: &str| var(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let mut out = vec![];
        if let Some(v) = get("REMOTEJECT_TLS").filter(|v| !["auto", "off", "http", "files"].contains(&v.to_lowercase().as_str())) {
            out.push(tf("REMOTEJECT_TLS={} gibt es nicht (auto, off oder files), es gilt auto.", "REMOTEJECT_TLS={} does not exist (auto, off or files), auto is used.", &[&v]));
        }
        if let Some(v) = get("REMOTEJECT_KEEP").filter(|v| v.parse::<usize>().is_err()) {
            out.push(tf("REMOTEJECT_KEEP={} ist keine Zahl, es gilt {}.", "REMOTEJECT_KEEP={} is not a number, {} is used.", &[&v, &DEFAULT_KEEP.to_string()]));
        }
        if let Some(v) = get("REMOTEJECT_PER_IP").filter(|v| !v.parse().is_ok_and(|n| (1..=MAX_PER_IP).contains(&n))) {
            out.push(tf(
                "REMOTEJECT_PER_IP={} ist keine Zahl von 1 bis {}, es gilt {}.",
                "REMOTEJECT_PER_IP={} is not a number from 1 to {}, {} is used.",
                &[&v, &MAX_PER_IP.to_string(), &DEFAULT_PER_IP.to_string()],
            ));
        }
        if let Some(v) = get("REMOTEJECT_MAX_UPLOAD_MB").filter(|v| !v.parse().is_ok_and(|n| (1..=MAX_UPLOAD_MB).contains(&n))) {
            out.push(tf(
                "REMOTEJECT_MAX_UPLOAD_MB={} ist keine Zahl von 1 bis {}, es gilt {}.",
                "REMOTEJECT_MAX_UPLOAD_MB={} is not a number from 1 to {}, {} is used.",
                &[&v, &MAX_UPLOAD_MB.to_string(), &DEFAULT_MAX_UPLOAD_MB.to_string()],
            ));
        }
        if get("REMOTEJECT_INIT_TOKEN").is_some_and(|v| v.chars().count() < INIT_TOKEN_LEN) {
            out.push(tf(
                "Der Einrichtungscode in REMOTEJECT_INIT_TOKEN ist kürzer als {} Zeichen und lässt sich leichter erraten.",
                "The setup code in REMOTEJECT_INIT_TOKEN is shorter than {} characters and easier to guess.",
                &[&INIT_TOKEN_LEN.to_string()],
            ));
        }
        if get("REMOTEJECT_INIT_TOKEN").is_some_and(|v| !code_works(&v)) {
            out.push(
                t(
                    "Der Einrichtungscode in REMOTEJECT_INIT_TOKEN enthält Umlaute oder andere Sonderzeichen außerhalb von ASCII, so nimmt ihn das Programm nicht an.",
                    "The setup code in REMOTEJECT_INIT_TOKEN contains characters outside of ASCII, such as umlauts, the program cannot use it like this.",
                )
                .into(),
            );
        }
        for p in get("REMOTEJECT_TRUSTED_PROXY").iter().flat_map(|v| v.split(',')).map(str::trim).filter(|p| !p.is_empty() && trusted_proxy(p).is_none()) {
            out.push(tf("REMOTEJECT_TRUSTED_PROXY: {} ist weder IP-Adresse noch Netz und zählt nicht.", "REMOTEJECT_TRUSTED_PROXY: {} is neither an IP address nor a network and is ignored.", &[p]));
        }
        out
    }
}

/// Der Einrichtungscode kommt in einer HTTP-Kopfzeile, dort geht nur druckbares ASCII.
pub fn code_works(code: &str) -> bool {
    code.chars().all(|c| c.is_ascii_graphic() || c == ' ')
}

/// Zeile auf der Konsole (Docker-Log, `edition::SERVICE_LOG`). `println!` bräche ab, wenn dort nichts mehr
/// ankommt (Datenträger voll, Gegenstelle weg), und risse die laufende Anfrage mit.
pub fn say(line: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}").and_then(|_| out.flush());
}

/// Logzeilen auch auf der Konsole ausgeben? Der Windows-Dienst schaltet das ab: sie stehen in
/// server.log, `edition::SERVICE_LOG` ist für Startmeldungen und Fehler.
pub static ECHO_LOG: AtomicBool = AtomicBool::new(true);

/// Anfragen, die noch etwas hochladen, schreiben oder beantworten: darauf wartet das Anhalten.
static BUSY: AtomicUsize = AtomicUsize::new(0);

struct Busy;

impl Busy {
    fn new() -> Busy {
        BUSY.fetch_add(1, Ordering::SeqCst);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.fetch_sub(1, Ordering::SeqCst);
    }
}

/// So lange wartet der Server beim Anhalten auf laufende Uploads.
pub const STOP_LIMIT: Duration = Duration::from_secs(20);

/// Hält den Server von einem anderen Thread aus an (Dienststopp, SIGTERM): keine neuen Anfragen
/// mehr, `Handle::wait` kehrt zurück, wenn die laufenden fertig sind.
pub struct Stopper {
    stop: Arc<AtomicBool>,
    server: Arc<Server>,
}

impl Stopper {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.server.unblock();
    }
}

pub struct Handle {
    pub addr: SocketAddr,
    /// SHA-256-Fingerabdruck des Zertifikats (bei HTTPS).
    pub fingerprint: Option<String>,
    stop: Arc<AtomicBool>,
    server: Arc<Server>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// TLS-Annahme (bei eigenem TLS)
    front: Option<std::thread::JoinHandle<()>>,
    /// Zustand, damit Tests etwa eine Sperre ablaufen lassen können
    #[cfg(test)]
    state: Arc<Mutex<State>>,
}

impl Handle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.server.unblock();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Some(f) = self.front.take() {
            // Die Annahme wartet auf die nächste Verbindung: eine aufbauen, damit sie das Ende sieht
            let _ = std::net::TcpStream::connect_timeout(&self.addr, Duration::from_secs(2));
            let _ = f.join();
        }
    }

    pub fn stopper(&self) -> Stopper {
        Stopper { stop: self.stop.clone(), server: self.server.clone() }
    }

    /// Wartet, bis der Server endet. `true`: über `Stopper` angehalten, laufende Uploads sind dann
    /// fertig (höchstens `STOP_LIMIT`). `false`: er nimmt aus einem anderen Grund nichts mehr an.
    pub fn wait(mut self) -> bool {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if !self.stop.load(Ordering::SeqCst) {
            return false;
        }
        let end = Instant::now() + STOP_LIMIT;
        while BUSY.load(Ordering::SeqCst) > 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        // Mit eigenem TLS läuft die letzte Antwort noch durch die Weiterleitung
        std::thread::sleep(Duration::from_millis(300));
        true
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::rngs::OsRng.fill_bytes(&mut b);
    hex(&b)
}

/// Fingerabdruck eines Zertifikats (DER) wie ihn der Client anzeigt: SHA256:AB:CD:...
pub fn cert_fingerprint(der: &[u8]) -> String {
    use sha2::Digest;
    let h = sha2::Sha256::digest(der);
    format!("SHA256:{}", h.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"))
}

/// Fingerabdruck des selbst signierten Zertifikats im Datenordner, `None`, solange es keins gibt.
pub fn stored_fingerprint(data_dir: &Path) -> Option<String> {
    pem_fingerprint(&std::fs::read(data_dir.join("server-cert.pem")).ok()?).ok()
}

/// Nähme der Server dieses Zertifikat mit diesem Schlüssel? Dann dessen Fingerabdruck.
pub fn check_cert(cert: &Path, key: &Path) -> Res<String> {
    let (cert, key, fingerprint) = read_cert(cert, key)?;
    tls::config(&cert, &key).map(|_| fingerprint)
}

/// Einrichtungscode aus dem Datenordner, `None`, solange es keinen gibt. Legt anders als `init_token` nie einen an.
pub fn stored_init_token(data_dir: &Path) -> Option<String> {
    let text = conf::decode(&std::fs::read(data_dir.join(edition::SETUP_FILE)).ok()?).ok()?;
    Some(text.trim().to_string()).filter(|t| !t.is_empty())
}

fn load_or_create_cert(dir: &Path, host: &str) -> Res<(Vec<u8>, Vec<u8>, String)> {
    let cert_p = dir.join("server-cert.pem");
    let key_p = dir.join("server-key.pem");
    if !cert_p.exists() || !key_p.exists() {
        let ck = rcgen::generate_simple_self_signed(vec![host.to_string(), "localhost".into()]).map_err(|e| e.to_string())?;
        std::fs::write(&cert_p, ck.cert.pem()).map_err(|e| e.to_string())?;
        write_private(&key_p, ck.key_pair.serialize_pem().as_bytes()).map_err(|e| e.to_string())?;
    }
    read_cert(&cert_p, &key_p)
}

fn read_cert(cert_p: &Path, key_p: &Path) -> Res<(Vec<u8>, Vec<u8>, String)> {
    let cert = std::fs::read(cert_p).map_err(|e| format!("{}: {e}", cert_p.display()))?;
    let key = std::fs::read(key_p).map_err(|e| format!("{}: {e}", key_p.display()))?;
    let fingerprint = pem_fingerprint(&cert)?;
    Ok((cert, key, fingerprint))
}

fn pem_fingerprint(cert: &[u8]) -> Res<String> {
    let text = String::from_utf8_lossy(cert).to_string();
    let b64: String = text.lines().skip_while(|l| !l.starts_with("-----BEGIN CERTIFICATE")).skip(1).take_while(|l| !l.starts_with("-----END")).collect();
    let der = base64_decode(&b64).ok_or(t("Zertifikat nicht lesbar", "Certificate cannot be read"))?;
    Ok(cert_fingerprint(&der))
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = vec![];
    let mut buf = 0u32;
    let mut n = 0;
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        let v = T.iter().position(|x| *x == c)? as u32;
        buf = (buf << 6) | v;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((buf >> n) as u8);
            buf &= (1 << n) - 1;
        }
    }
    Some(out)
}

struct Session {
    db: String,
    user_id: String,
    username: String,
    expires: Instant,
    /// Signierschlüssel der Anmeldung: ist er nicht mehr der neueste (Reset, Kennwortwechsel),
    /// endet die Sitzung.
    key: Vec<u8>,
}

struct Lock {
    user_id: String,
    username: String,
    expires: Instant,
    /// Seit wann gehalten (Leser-Sperren dürfen nach kurzer Zeit übernommen werden).
    since: Instant,
    /// Inhaber hat die Rolle Leser (braucht die Sperre nur kurz).
    reader: bool,
    /// Gerade läuft der Upload: nicht verfallen lassen, kein Sperrverbot (solange er vorankommt).
    uploading: Option<Arc<Upload>>,
}

/// Laufender Upload unter einer Sperre.
struct Upload {
    start: Instant,
    /// Bisher angekommen
    bytes: AtomicU64,
}

impl Upload {
    /// Alles angekommen: ab jetzt braucht nur noch der Server Zeit
    const DONE: u64 = u64::MAX;

    fn too_slow(&self, pace: &Pace) -> bool {
        let n = self.bytes.load(Ordering::Relaxed);
        n != Self::DONE && pace.too_slow(self.start.elapsed(), n)
    }
}

/// Nach dieser Zeit übernimmt ein Bearbeiter oder Admin die Sperre eines Lesers.
const READER_LOCK: Duration = Duration::from_secs(5);

/// Wer eine Sperre ablaufen lässt statt sie freizugeben, darf so lange nicht neu sperren
/// (sonst könnte jemand, auch ein Leser, sie dauerhaft halten). Die Dauer nennt auch der Client
/// in seiner Meldung (`barred_text` in src/server/client.rs).
const LOCK_BAR: Duration = Duration::from_secs(60);

struct State {
    cfg: Config,
    /// Benutzte Challenges (bis zu ihrem Ablauf), damit jede nur einmal gilt. Gefüllt nur nach
    /// gültiger Signatur, also nicht von außen.
    used_nonces: HashMap<String, Instant>,
    /// Vertraute Reverse-Proxys (`Config::trusted_proxy`).
    trusted: Vec<(std::net::IpAddr, u8)>,
    /// Größter Upload in Bytes (`REMOTEJECT_MAX_UPLOAD_MB`)
    max_upload: u64,
    /// Je DB die zuletzt eingelesene Fassung (Kennung: Revision, Größe, Änderungszeit).
    db_cache: HashMap<String, (String, Arc<verify::Db>)>,
    /// Je DB die Datei, solange sie gerade jemand holt: viele langsame Empfänger teilen sich einen Puffer.
    file_cache: HashMap<String, (String, std::sync::Weak<Vec<u8>>)>,
    sessions: HashMap<String, Session>,
    locks: HashMap<String, Lock>,
    /// Geheimnis des Servers für Challenges und die Pseudo-Antworten an unbekannte Benutzernamen.
    secret: Vec<u8>,
    /// Login-Anfragen je IP: Beginn des Minutenfensters, Anzahl.
    rate: HashMap<(std::net::IpAddr, [u8; 16]), (Instant, u32)>,
    /// Wann die Login-Bremse zuletzt abgelaufene Einträge entfernt hat
    rate_swept: Instant,
    /// Privater Schlüssel, für den die Programme das OTP-Geheimnis verpacken (aus `secret`).
    otp_sk: [u8; 32],
    /// Je (Datenbank, Konto): zuletzt benutzter OTP-Zeitschritt (jeder Code gilt nur einmal).
    otp_used: HashMap<(String, String), u64>,
    /// Je (Datenbank, Konto): falsche OTP-Codes seit dem ersten Fehlversuch.
    otp_fails: HashMap<(String, String), (Instant, u32)>,
    /// (Datenbank, Konto) -> gesperrt bis: hat eine Sperre ablaufen lassen.
    lock_barred: HashMap<(String, String), Instant>,
    /// Bei eigenem TLS: interner Port -> echte Adresse des Clients.
    origins: tls::Origins,
    /// Logzeilen, die auch ohne Konto entstehen: Beginn des Minutenfensters, Anzahl.
    noise: (Instant, u32),
}

/// So viele Logzeilen je Minute darf auslösen, wer kein Konto hat. Sonst verdrängte er mit erfundenen
/// Anmeldungen alles andere aus server.log oder füllte den Datenträger.
const NOISE_PER_MINUTE: u32 = 30;

/// Fremder öffentlicher Schlüssel, gegen den der Server die Anmeldung unbekannter Konten prüft: die
/// Antwort dauert dann so lange wie bei echten und verrät nicht, ob es das Konto gibt.
fn no_account_key() -> &'static [u8] {
    static KEY: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        let mut seed = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key().to_bytes().to_vec()
    })
}

/// Höchstens so viele falsche OTP-Codes je (Datenbank, Konto) in OTP_LOCK, gezählt ab dem ersten
/// Fehlversuch. Danach gilt bis zum Ende dieses Fensters auch ein richtiger Code nicht.
const OTP_MAX_FAILS: u32 = 5;
const OTP_LOCK: Duration = Duration::from_secs(300);

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Login-Anfragen (login-info, challenge, session) je IP und Minute; eine Anmeldung braucht drei.
const LOGIN_PER_MINUTE: u32 = 60;
/// Ab dieser Größe wird server.log zu server.log.1 (die vorige fällt weg).
const LOG_ROTATE: u64 = 10 * 1024 * 1024;

/// Ergebnis der Login-Bremse: erlaubt, erste Anfrage dieser Minute, gehört ins Log (Bremse greift
/// gerade erst). So schreibt eine Flut abgewiesener Anfragen nicht je Anfrage eine Logzeile.
struct Gate {
    ok: bool,
    first: bool,
    note: bool,
}

/// Revision vom Client: wird als Datei und Kopfzeile weitergegeben, also nur einfache Zeichen
/// (der Client schickt eine UUID).
fn valid_revision(r: &str) -> bool {
    !r.is_empty() && r.len() <= 100 && r.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Deterministische Pseudo-Bytes aus dem Server-Geheimnis: unbekannte Benutzernamen bekommen
/// bei jeder Abfrage dieselbe, echt aussehende Antwort und sind so nicht von echten zu unterscheiden.
fn pseudo(secret: &[u8], label: &str, db: &str, user: &str, n: usize) -> Vec<u8> {
    use sha2::Digest;
    let mut out = vec![];
    let mut i = 0u32;
    while out.len() < n {
        let mut h = sha2::Sha256::new();
        // Nur ASCII falten, genau wie die Suche nach echten Konten (user_by_name): sonst verrät
        // eine Schreibweise mit Umlauten in Großbuchstaben, ob es den Namen gibt
        for part in [secret, label.as_bytes(), db.as_bytes(), user.to_ascii_lowercase().as_bytes(), &i.to_le_bytes()] {
            h.update((part.len() as u64).to_le_bytes());
            h.update(part);
        }
        out.extend(h.finalize());
        i += 1;
    }
    out.truncate(n);
    out
}

/// Schreibt eine Datei, die nur der Server-Benutzer lesen darf (Schlüssel, Codes).
fn write_private(p: &Path, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p)?;
        f.write_all(data)?;
        // Ältere Dateien (vorher angelegt) ebenfalls einschränken
        use std::os::unix::fs::PermissionsExt;
        return std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    std::fs::write(p, data)
}

/// Bestehende Geheimnis-Dateien auf "nur Besitzer" setzen (unter Windows wirkungslos).
fn restrict_existing(data_dir: &Path) {
    #[cfg(unix)]
    for name in ["server-key.pem", "server-secret.bin", edition::SETUP_FILE] {
        use std::os::unix::fs::PermissionsExt;
        let p = data_dir.join(name);
        if p.exists() {
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = data_dir;
}

/// Liest das Server-Geheimnis aus dem Datenordner oder legt es an.
/// Gibt es die Datei, aber sie ist nicht lesbar oder hat die falsche Größe, startet der Server
/// nicht: ein still neu erzeugtes Geheimnis änderte die Antworten zu unbekannten Namen und
/// machte die OTP-Prüfung aller Konten unbrauchbar (Abhilfe dann `--otp-reset`).
fn load_or_create_secret(data_dir: &Path) -> Res<Vec<u8>> {
    let p = data_dir.join("server-secret.bin");
    if p.exists() {
        let b = std::fs::read(&p).map_err(|e| {
            tf(
                "{} nicht lesbar ({}). Rechte prüfen; die Datei nicht löschen, sie gehört zum Datenordner.",
                "{} cannot be read ({}). Check the permissions; do not delete the file, it belongs to the data folder.",
                &[&p.display().to_string(), &e.to_string()],
            )
        })?;
        if b.len() != 32 {
            return Err(tf(
                "{} ist beschädigt ({} statt 32 Byte). Aus der Sicherung zurückholen.",
                "{} is damaged ({} instead of 32 bytes). Restore it from the backup.",
                &[&p.display().to_string(), &b.len().to_string()],
            ));
        }
        return Ok(b);
    }
    let mut b = vec![0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    write_private(&p, &b).map_err(|e| tf("{} lässt sich nicht anlegen: {}", "{} cannot be created: {}", &[&p.display().to_string(), &e.to_string()]))?;
    Ok(b)
}

/// Notfall auf dem Server (`remoteject-server --otp-reset`): leert den Server-Teil des OTP für die
/// genannten Konten (alle, wenn keins genannt ist). Bei der nächsten Anmeldung prüft das
/// Programm den Code selbst und verpackt ihn für den aktuellen Server-Schlüssel neu. Für den
/// Fall, dass server-secret.bin verloren oder neu ist. Bei angehaltenem Server ausführen.
/// Hat sich etwas geändert, bekommt die Datenbank eine neue Revision (`<name>.rev` daneben, wenn
/// es die gibt): sonst holten die PCs den neuen Stand nicht, und ihr nächster Upload mit den
/// alten `otp_server` anderer Konten würde abgelehnt.
pub fn clear_server_otp(db: &Path, users: &[String]) -> Res<usize> {
    let c = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(|e| format!("{}: {e}", db.display()))?;
    let n = if users.is_empty() {
        c.execute("UPDATE users SET otp_server=NULL WHERE otp_server IS NOT NULL", [])
    } else {
        let mut n = 0;
        for u in users {
            n += c.execute("UPDATE users SET otp_server=NULL WHERE username=?1 COLLATE NOCASE AND otp_server IS NOT NULL", [u]).map_err(|e| e.to_string())?;
        }
        Ok(n)
    }
    .map_err(|e| e.to_string())?;
    drop(c);
    let rev = db.with_extension("rev");
    if n > 0 && rev.exists() {
        if let (Some(dir), Some(name), Ok(now)) = (db.parent(), db.file_stem().and_then(|s| s.to_str()), std::fs::read_to_string(&rev)) {
            let mut past = files::past_revisions(dir, name);
            past.push(now.trim().to_string());
            // Scheitert das, fehlt nur diese eine in der Liste
            let _ = files::save_past_revisions(dir, name, &past);
        }
        // Ein zweiter Lauf fände nichts mehr zu leeren: deshalb sagen, was von Hand zu tun ist
        std::fs::write(&rev, random_hex(16)).map_err(|e| {
            tf(
                "OTP ist zurückgesetzt, aber {} ließ sich nicht schreiben ({}). Rechte prüfen und darin eine neue Revision eintragen (beliebige Buchstaben und Ziffern).",
                "OTP has been reset, but {} could not be written ({}). Check the permissions and enter a new revision there (any letters and digits).",
                &[&rev.display().to_string(), &e.to_string()],
            )
        })?;
    }
    Ok(n)
}

/// Vertraute Reverse-Proxys: IPs oder Netze (etwa "172.16.0.0/12" für ein Docker-Netz).
/// Unlesbare Einträge fallen weg (`Config::notes` meldet sie).
fn trusted_proxies(list: &[String]) -> Vec<(std::net::IpAddr, u8)> {
    list.iter().filter_map(|p| trusted_proxy(p)).collect()
}

fn trusted_proxy(p: &str) -> Option<(std::net::IpAddr, u8)> {
    let p = p.trim();
    let (ip, bits) = p.split_once('/').map(|(a, b)| (a, b.parse::<u8>().ok())).unwrap_or((p, None));
    let ip: std::net::IpAddr = ip.parse().ok()?;
    Some((ip, bits.unwrap_or(if ip.is_ipv4() { 32 } else { 128 })))
}

/// Adresse aus X-Forwarded-For. Manche Proxys hängen den Port an (`10.0.0.5:51234`,
/// `[fd00::5]:51234`) oder schreiben IPv6 in Klammern.
fn forwarded_ip(s: &str) -> Option<std::net::IpAddr> {
    let s = s.trim();
    let ip: std::net::IpAddr = s.parse().ok().or_else(|| s.parse::<SocketAddr>().ok().map(|a| a.ip())).or_else(|| s.strip_prefix('[')?.strip_suffix(']')?.parse().ok())?;
    Some(ip.to_canonical())
}

fn in_net(ip: std::net::IpAddr, net: std::net::IpAddr, bits: u8) -> bool {
    match (ip, net) {
        (std::net::IpAddr::V4(a), std::net::IpAddr::V4(b)) => {
            let m = if bits == 0 { 0 } else { u32::MAX << (32 - bits.min(32)) };
            u32::from(a) & m == u32::from(b) & m
        }
        (std::net::IpAddr::V6(a), std::net::IpAddr::V6(b)) => {
            let m = if bits == 0 { 0 } else { u128::MAX << (128 - bits.min(128)) };
            u128::from(a) & m == u128::from(b) & m
        }
        _ => false,
    }
}

/// Adresse des Clients: bei eigenem TLS über die interne Weiterleitung nachgeschlagen.
fn real_ip(origins: &tls::Origins, req: &Request) -> std::net::IpAddr {
    let direct = req.remote_addr().copied();
    let unknown = std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
    match direct {
        Some(a) if a.ip().is_loopback() => origins.lock().unwrap_or_else(|p| p.into_inner()).get(&a.port()).copied().unwrap_or(a.ip()),
        Some(a) => a.ip(),
        None => unknown,
    }
    // Lauscht der Server auf [::], kommen IPv4-Clients als ::ffff:10.0.0.5
    .to_canonical()
}

/// Absender einer Anfrage. X-Forwarded-For zählt nur, wenn die direkte Gegenstelle ein
/// vertrauter Proxy ist (`REMOTEJECT_TRUSTED_PROXY`), und dann die letzte Adresse der letzten Kopfzeile
/// (die hängt der Proxy selbst an, manche als eigene Zeile; was davor steht, kann der Client frei
/// erfinden).
fn client_ip(st: &State, req: &Request) -> std::net::IpAddr {
    let direct = real_ip(&st.origins, req);
    if st.trusted.iter().any(|(net, bits)| in_net(direct, *net, *bits)) {
        if let Some(ip) = req.headers().iter().rfind(|h| h.field.equiv("X-Forwarded-For")).and_then(|h| h.value.as_str().rsplit(',').next().and_then(forwarded_ip)) {
            return ip;
        }
    }
    direct
}

impl State {
    /// Eingelesene DB, aus dem Zwischenspeicher, solange sich die Datei nicht geändert hat.
    fn cached_db(&mut self, name: &str) -> Res<Arc<verify::Db>> {
        let tag = self.tag(name).map_err(|e| e.to_string())?;
        if let Some((t, db)) = self.db_cache.get(name) {
            if *t == tag {
                return Ok(db.clone());
            }
        }
        let db = Arc::new(verify::Db::open(&self.db_path(name))?);
        self.db_cache.insert(name.to_string(), (tag, db.clone()));
        Ok(db)
    }

    /// Kennung des Stands einer Datenbankdatei: Revision, Größe, Änderungszeit.
    fn tag(&self, name: &str) -> std::io::Result<String> {
        let meta = std::fs::metadata(self.db_path(name))?;
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
        Ok(format!("{}|{}|{mtime}", self.revision(name), meta.len()))
    }

    /// Inhalt der Datenbankdatei zum Verschicken. Ein geöffneter Stand statt der Kopie hielte unter
    /// Windows das nächste Speichern auf.
    fn file_bytes(&mut self, name: &str) -> std::io::Result<Arc<Vec<u8>>> {
        let tag = self.tag(name)?;
        if let Some(b) = self.file_cache.get(name).filter(|(t, _)| *t == tag).and_then(|(_, w)| w.upgrade()) {
            return Ok(b);
        }
        let bytes = Arc::new(std::fs::read(self.db_path(name))?);
        self.file_cache.insert(name.to_string(), (tag, Arc::downgrade(&bytes)));
        Ok(bytes)
    }

    /// Größter Upload für diese Datenbank: die Einstellung, aber Platz zum Wachsen für jede, die es schon gibt.
    fn upload_limit(&self, name: &str) -> u64 {
        let now = std::fs::metadata(self.db_path(name)).map(|m| m.len()).unwrap_or(0);
        self.max_upload.max((now * 2).min(MAX_UPLOAD_MB << 20))
    }

    /// Wie `log`, für Zeilen, die auch ohne Konto entstehen (`NOISE_PER_MINUTE`).
    fn log_noise(&mut self, line: &str) {
        self.noise_over();
        self.noise.1 += 1;
        if self.noise.1 <= NOISE_PER_MINUTE {
            self.log(line);
        }
    }

    /// Ist die Minute um, die Zahl der ausgelassenen Zeilen nachtragen und neu zählen.
    fn noise_over(&mut self) {
        if self.noise.0.elapsed() < Duration::from_secs(60) {
            return;
        }
        let skipped = self.noise.1.saturating_sub(NOISE_PER_MINUTE);
        if skipped > 0 {
            self.log(&tf("{} weitere abgelehnte Anmeldungen und Versuche nicht einzeln aufgeführt", "{} more rejected sign-ins and attempts not listed one by one", &[&skipped.to_string()]));
        }
        self.noise = (Instant::now(), 0);
    }

    /// Darf diese Adresse für dieses Konto (oder diesen Namen) noch eine Login-Anfrage stellen?
    /// Je Konto getrennt: hinter einem Proxy teilen sich sonst alle eine Adresse, und ein
    /// Angreifer verbraucht mit Anfragen zu erfundenen Namen den Topf aller.
    /// Konto oder Name nur als kurzer Hash (er kommt vom Client und kann Kilobytes lang sein), und
    /// abgelaufene Einträge räumt höchstens ein Aufruf je Sekunde ab (nicht jeder unter der Sperre).
    /// IPv6 zählt je /64 wie bei den Verbindungen, sonst hätte ein Anschluss beliebig viele Töpfe.
    fn allow_login(&mut self, ip: std::net::IpAddr, key: &str) -> Gate {
        use sha2::Digest;
        let ip = tls::slot_ip(ip);
        let now = Instant::now();
        let minute = Duration::from_secs(60);
        if now.duration_since(self.rate_swept) >= Duration::from_secs(1) {
            self.rate.retain(|_, (start, _)| now.duration_since(*start) < minute);
            // Fehlversuche mit OTP, deren Fenster um ist (sonst gingen sie nur mit einem richtigen
            // Code weg, bei einem Konto, das sich nie wieder meldet, nie)
            self.otp_fails.retain(|_, (since, _)| now.duration_since(*since) < OTP_LOCK);
            self.rate_swept = now;
            self.noise_over();
        }
        let mut k = [0u8; 16];
        k.copy_from_slice(&sha2::Sha256::digest(key.to_lowercase().as_bytes())[..16]);
        let e = self.rate.entry((ip, k)).or_insert((now, 0));
        if now.duration_since(e.0) >= minute {
            *e = (now, 0);
        }
        e.1 += 1;
        Gate { ok: e.1 <= LOGIN_PER_MINUTE, first: e.1 == 1, note: e.1 == LOGIN_PER_MINUTE + 1 }
    }

    /// Challenge ohne Zustand: Zeit und Zufall, mit dem Server-Geheimnis an DB und Konto
    /// gebunden. Ohne Konto lässt sich so keine Tabelle füllen.
    fn challenge(&self, db: &str, uid: &str) -> String {
        let (ts, rand) = (unix_now(), random_hex(16));
        format!("{ts}.{rand}.{}", hex(&self.challenge_mac(db, uid, ts, &rand)))
    }

    fn challenge_mac(&self, db: &str, uid: &str, ts: u64, rand: &str) -> Vec<u8> {
        pseudo(&self.secret, "challenge", db, &format!("{uid}|{ts}|{rand}"), 32)
    }

    /// Gültig, nicht älter als 60 s und noch nicht benutzt?
    fn challenge_ok(&self, db: &str, uid: &str, nonce: &str) -> bool {
        let mut p = nonce.splitn(3, '.');
        let (Some(ts), Some(rand), Some(mac)) = (p.next(), p.next(), p.next()) else { return false };
        let Ok(ts) = ts.parse::<u64>() else { return false };
        let age = unix_now().saturating_sub(ts);
        age <= 60 && ts <= unix_now() + 5 && same(&hex(&self.challenge_mac(db, uid, ts, rand)), mac) && !self.used_nonces.contains_key(nonce)
    }
}

const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
const LOCK_TTL: Duration = Duration::from_secs(120);
/// Body ohne gültige Sitzung oder Einrichtungscode (Login-Daten, sonst nichts).
const MAX_SMALL_BODY: u64 = 16 * 1024;
/// Gleichzeitige Verbindungen insgesamt: jede bekommt einen eigenen Thread.
const MAX_CONNECTIONS: usize = 256;
/// Beim Hochladen darf so lange gar nichts ankommen (das Mindesttempo regelt `UPLOAD_PACE`).
const UPLOAD_STALL: Duration = Duration::from_secs(120);
/// So lange verwirft der Server den Rest eines Bodys, den er nicht annimmt: das Programm liest die Antwort
/// erst, wenn es alles geschickt hat, und gibt nach derselben Zeit auf (`LIMITS` in src/server/http.rs).
const DISCARD: Duration = Duration::from_secs(60);

/// Grenzen für gleichzeitige Verbindungen.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) per_ip: usize,
    pub(crate) total: usize,
}

impl Limits {
    fn new(cfg: &Config) -> Limits {
        match cfg.tls {
            // Hinter einem Reverse-Proxy kommen alle Verbindungen von dessen IP: nur die Gesamtgrenze
            Tls::Off => Limits { per_ip: MAX_CONNECTIONS, total: MAX_CONNECTIONS },
            // Eine einzelne Adresse belegt nie mehr als die Hälfte
            _ => Limits { per_ip: cfg.per_ip, total: MAX_CONNECTIONS.max(cfg.per_ip * 2) },
        }
    }
}

/// Was eine Anfrage als Body schicken darf.
enum Admit {
    /// Login-Daten, sonst nichts (`MAX_SMALL_BODY`)
    Small,
    /// Neue Datenbank mit richtigem Einrichtungscode, höchstens so viele Bytes
    Create(u64),
    /// Upload unter der eigenen Sperre: Grenze, Datenbank, Stand
    File(u64, String, Arc<Upload>),
    /// Zu viele Versuche mit dem Einrichtungscode
    TooMany,
    /// Unter der Sperre lädt schon jemand hoch
    Running,
}

/// Wie viel Body darf diese Anfrage schicken? Groß nur mit Einrichtungscode oder für eine
/// Sitzung dieser Datenbank, die gerade die Sperre hält; so kann niemand ohne Anmeldung
/// Speicher füllen. Die Sperre gilt dann als "lädt hoch" (verfällt nicht, solange der Body
/// kommt), und unter ihr läuft nur ein Upload: jeder liegt ganz im Speicher.
/// Die Bremse für den Einrichtungscode greift vor dem Vergleich: sonst verriete schon die Menge, die der
/// Server annimmt, ob er stimmt.
fn admit(st: &mut State, req: &Request) -> Admit {
    if *req.method() != Method::Put {
        return Admit::Small;
    }
    let path = req.url().split('?').next().unwrap_or("");
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    match parts.as_slice() {
        ["api", "db", name, "create", ..] if valid_name(name) => {
            let ip = client_ip(st, req);
            let gate = st.allow_login(ip, "create");
            if !gate.ok {
                if gate.note {
                    st.log_noise(&tf("{}: zu viele Versuche mit dem Einrichtungscode von {}", "{}: too many attempts with the setup code from {}", &[name, &ip.to_string()]));
                }
                return Admit::TooMany;
            }
            if header(req, "X-Init-Token").is_some_and(|t| same(&t, &st.cfg.init_token)) {
                return Admit::Create(st.upload_limit(name));
            }
        }
        ["api", "db", name, "file", ..] => {
            let now = Instant::now();
            let bearer = header(req, "Authorization").and_then(|h| h.strip_prefix("Bearer ").map(|s| s.trim().to_string())).unwrap_or_default();
            let user = st.sessions.get(&bearer).filter(|s| s.expires > now && s.db == *name).map(|s| s.user_id.clone());
            let limit = st.upload_limit(name);
            if let (Some(u), Some(l)) = (user, st.locks.get_mut(*name)) {
                if l.user_id == u {
                    if l.uploading.as_ref().is_some_and(|up| !up.too_slow(&UPLOAD_PACE)) {
                        return Admit::Running;
                    }
                    let up = Arc::new(Upload { start: now, bytes: AtomicU64::new(0) });
                    l.uploading = Some(up.clone());
                    return Admit::File(limit, name.to_string(), up);
                }
            }
        }
        _ => {}
    }
    Admit::Small
}

/// Vergleich in konstanter Zeit (Einrichtungscode).
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Platz für eine Verbindung; wird beim Drop wieder frei.
pub(crate) struct Slot {
    counts: Arc<Mutex<HashMap<std::net::IpAddr, usize>>>,
    ip: std::net::IpAddr,
}

impl Slot {
    pub(crate) fn take(counts: &Arc<Mutex<HashMap<std::net::IpAddr, usize>>>, ip: std::net::IpAddr, limits: Limits) -> Option<Slot> {
        let mut c = counts.lock().unwrap_or_else(|p| p.into_inner());
        let total: usize = c.values().sum();
        if c.get(&ip).copied().unwrap_or(0) >= limits.per_ip || total >= limits.total {
            return None;
        }
        *c.entry(ip).or_insert(0) += 1;
        Some(Slot { counts: counts.clone(), ip })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut c = self.counts.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(n) = c.get_mut(&self.ip) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                c.remove(&self.ip);
            }
        }
    }
}

/// Name einer Vorversion: UTC mit Millisekunden, sortiert wie die Zeit (JJJJMMTT-hhmmssmmmZ).
fn version_stamp() -> String {
    jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S%3fZ").to_string()
}

/// Zeitstempel einer Logzeile in Ortszeit.
fn log_stamp() -> String {
    jiff::Zoned::now().strftime("%Y-%m-%d %H:%M:%S").to_string()
}

/// Logzeile aus teils fremden Angaben (Benutzer-ID, Name, Fehlertext): Steuerzeichen werden
/// sichtbar maskiert (keine erfundenen Zeilen, keine Terminal-Sequenzen), die Länge ist begrenzt.
fn log_line(line: &str) -> String {
    const MAX: usize = 500;
    let mut out = String::new();
    for (n, c) in line.chars().enumerate() {
        if n == MAX {
            out.push_str(" …");
            break;
        }
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl State {
    fn db_path(&self, name: &str) -> PathBuf {
        files::db_path(&self.cfg.data_dir, name)
    }

    fn revision(&self, name: &str) -> String {
        std::fs::read_to_string(files::rev_path(&self.cfg.data_dir, name)).unwrap_or_default()
    }

    /// Frühere Revisionen, neueste zuletzt.
    fn past_revisions(&self, name: &str) -> Vec<String> {
        files::past_revisions(&self.cfg.data_dir, name)
    }

    /// Hatte die Datenbank diese Revision schon einmal? Wer sie noch kennt, hielte einen neuen Stand
    /// darunter für seinen eigenen.
    fn used_before(&self, name: &str, rev: &str) -> bool {
        rev != self.revision(name) && self.past_revisions(name).iter().any(|r| r == rev)
    }

    /// Vor jeder neuen Revision: die bisherige zu den früheren.
    fn keep_revision(&self, name: &str) {
        let (mut past, now) = (self.past_revisions(name), self.revision(name));
        if now.is_empty() || past.last() == Some(&now) {
            return;
        }
        past.push(now);
        if let Err(e) = files::save_past_revisions(&self.cfg.data_dir, name, &past) {
            self.log(&tf("{}: frühere Revisionen nicht gespeichert: {}", "{}: earlier revisions not saved: {}", &[name, &e.to_string()]));
        }
    }

    fn log(&self, line: &str) {
        let line = log_line(line);
        let ts = log_stamp();
        use std::io::Write;
        let path = self.cfg.data_dir.join("server.log");
        if std::fs::metadata(&path).map(|m| m.len() > LOG_ROTATE).unwrap_or(false) {
            let old = self.cfg.data_dir.join("server.log.1");
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(&path, &old);
        }
        let written = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| writeln!(f, "{ts} {line}"));
        if ECHO_LOG.load(Ordering::Relaxed) || written.is_err() {
            say(&format!("{ts} {line}"));
        }
    }

    /// Ersetzt die Datenbank und hebt mit `archive` die vorige Fassung auf.
    fn store(&self, name: &str, tmp: &Path, revision: &str, archive: bool) -> Res<()> {
        let path = self.db_path(name);
        if archive && path.exists() {
            let dir = self.cfg.data_dir.join("versions").join(name);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            // UTC im Namen: die Zeitumstellung bringt nichts durcheinander
            let old = dir.join(format!("{}.rdpdb", version_stamp()));
            std::fs::copy(&path, &old).and_then(|_| files::sync_file(&old)).map_err(|e| {
                // Keine halbe Fassung liegen lassen (Datenträger voll)
                let _ = std::fs::remove_file(&old);
                e.to_string()
            })?;
            versions::prune(&dir, self.cfg.keep_versions);
        }
        self.keep_revision(name);
        files::swap(&self.cfg.data_dir, name, tmp, revision).map_err(|e| e.to_string())
    }
}

/// Schreibt die Antwort in einem eigenen Thread: ein langsamer Empfänger hält so die übrigen
/// Anfragen nicht auf. Geht kein Thread mehr (Prozess- oder Speichergrenze), fällt nur diese
/// Antwort weg.
fn send<R: std::io::Read + Send + 'static>(req: Request, r: Response<R>) {
    let busy = Busy::new();
    let _ = std::thread::Builder::new().spawn(move || {
        let _busy = busy;
        let _ = req.respond(r);
    });
}

/// HTTPS mit eigenem Zertifikat: Browser sollen den Server nur noch so ansprechen (HSTS).
/// Hinter einem Reverse-Proxy setzt der das selbst.
static HSTS: AtomicBool = AtomicBool::new(false);

/// Kopfzeilen für jede Antwort: nichts zwischenspeichern, Typ nicht raten, nirgends einbetten.
fn harden<R: std::io::Read>(r: &mut Response<R>, no_store: bool) {
    let mut h = vec![("X-Content-Type-Options", "nosniff"), ("X-Frame-Options", "DENY"), ("Referrer-Policy", "no-referrer")];
    if no_store {
        h.push(("Cache-Control", "no-store"));
    }
    if HSTS.load(Ordering::Relaxed) {
        h.push(("Strict-Transport-Security", "max-age=31536000"));
    }
    for (k, v) in h {
        r.add_header(Header::from_bytes(k, v).expect("Header"));
    }
}

fn reply(req: Request, code: u16, body: serde_json::Value) {
    let mut r = Response::from_string(body.to_string()).with_status_code(code);
    r.add_header(Header::from_bytes("Content-Type", "application/json; charset=utf-8").expect("Header"));
    r.add_header(Header::from_bytes("Content-Security-Policy", "default-src 'none'; frame-ancestors 'none'").expect("Header"));
    harden(&mut r, true);
    send(req, r);
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Startseite im Browser: zeigt, dass der Server läuft und unter welcher Adresse der
/// Remoteject ihn erreicht.
fn start_page(st: &State, req: Request) {
    let host = header(&req, "X-Forwarded-Host").or_else(|| header(&req, "Host")).unwrap_or_else(|| "server".into());
    let proto = header(&req, "X-Forwarded-Proto").unwrap_or_else(|| if matches!(st.cfg.tls, Tls::Off) { "http".into() } else { "https".into() });
    let address = esc(&format!("{proto}://{host}"));
    let html = format!(
        r#"<!doctype html><html lang="{lang}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Remoteject-Server</title><style>
body{{font-family:Segoe UI,system-ui,sans-serif;background:#f3f4f6;color:#1f2937;margin:0;display:flex;justify-content:center;padding:40px 16px}}
main{{background:#fff;border-radius:12px;box-shadow:0 2px 12px #0001;max-width:560px;width:100%;padding:28px 32px}}
h1{{font-size:22px;margin:0 0 4px}} .ok{{color:#16a34a;font-weight:600}} code{{background:#f3f4f6;padding:2px 6px;border-radius:4px}}
p,li{{line-height:1.55}} small{{color:#6b7280}}
</style></head><body><main>
<h1>Remoteject-Server</h1><p class="ok">{running}</p>
<p>{connect}</p>
<ul><li>{server} <code>{address}</code></li><li>{database}</li></ul>
<p>{move_db}</p>
<p><small>{encrypted}</small></p>
</main></body></html>"#,
        lang = t("de", "en"),
        running = tf("Läuft (Version {})", "Running (version {})", &[env!("CARGO_PKG_VERSION")]),
        connect = t("Verbinden in Remoteject:", "To connect in Remoteject:"),
        server = t("Server-Adresse:", "Server address:"),
        database = t("Datenbank: der Name, unter dem sie auf den Server gekommen ist", "Database: the name it was given when it was moved to the server"),
        move_db = t(
            "Eine vorhandene Datenbank zieht ein Administrator in Remoteject auf den Server um. Dafür braucht es den Einrichtungscode aus dem Log des Servers.",
            "An administrator moves an existing database to the server in Remoteject. This requires the setup code from the server log.",
        ),
        encrypted = t(
            "Die Inhalte sind verschlüsselt, der Server selbst kann sie nicht lesen. Entschlüsselt wird nur in Remoteject.",
            "The contents are encrypted, the server itself cannot read them. They are only decrypted in Remoteject.",
        ),
    );
    let mut r = Response::from_string(html);
    r.add_header(Header::from_bytes("Content-Type", "text/html; charset=utf-8").expect("Header"));
    r.add_header(Header::from_bytes("Content-Security-Policy", "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'").expect("Header"));
    harden(&mut r, true);
    send(req, r);
}

/// Fehlerantwort. Der Client entscheidet nach `id` (`src/server/answer.rs`), `msg` ist zum Lesen da.
/// Clients bis 1.6.6 kennen nur die Texte: `need_otp`, `bad_otp`, `otp_used`, `otp_locked`, `bad_login` und
/// den Anfang von `rejected` deshalb nicht umformulieren.
fn err(req: Request, code: u16, id: &str, msg: &str) {
    reply(req, code, json!({ "error": msg, "id": id }));
}

fn header(req: &Request, name: &str) -> Option<String> {
    req.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name)).map(|h| h.value.as_str().to_string())
}

/// Mindesttempo eines Uploads: nach `grace` im Schnitt `rate` Bytes je Sekunde, höchstens `max`.
struct Pace {
    grace: Duration,
    rate: u64,
    max: Duration,
}

/// Solange ein Upload läuft, verfällt seine Sperre nicht. Ohne Mindesttempo könnte ein Konto, auch
/// ein Leser, alle anderen aussperren, indem es Byte für Byte sendet.
const UPLOAD_PACE: Pace = Pace { grace: Duration::from_secs(30), rate: 16 * 1024, max: Duration::from_secs(600) };

fn too_slow_text() -> &'static str {
    t("Das Hochladen war zu langsam.", "The upload was too slow.")
}

impl Pace {
    fn too_slow(&self, t: Duration, bytes: u64) -> bool {
        t > self.max || (bytes as f64) < t.saturating_sub(self.grace).as_secs_f64() * self.rate as f64
    }
}

/// `upload`: Mindesttempo prüfen und den Stand dort mitschreiben. Hier fällt ein langsamer Client
/// erst auf, wenn wieder etwas ankommt; schweigt er ganz, gibt `handle` die Sperre frei.
fn read_body(r: &mut dyn std::io::Read, limit: u64, upload: Option<(&Upload, &Pace)>) -> Res<Vec<u8>> {
    let mut buf = vec![];
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = match r.read(&mut chunk) {
            Ok(0) => {
                if let Some((up, _)) = upload {
                    up.bytes.store(Upload::DONE, Ordering::Relaxed);
                }
                return Ok(buf);
            }
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        };
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() as u64 > limit {
            return Err(t("Datei zu groß.", "File too large.").into());
        }
        if let Some((up, pace)) = upload {
            up.bytes.store(buf.len() as u64, Ordering::Relaxed);
            if up.too_slow(pace) {
                return Err(too_slow_text().into());
            }
        }
    }
}

/// Dekodiert %XX (UTF-8) in Query-Werten, etwa Benutzernamen mit Umlauten oder '&'.
fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
            let h = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
            out.push(h(b[i + 1]) << 4 | h(b[i + 2]));
            i += 3;
            continue;
        }
        // '+' bleibt '+': Leerzeichen kommen als %20
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn query(url: &str) -> HashMap<String, String> {
    url.split_once('?')
        .map(|(_, q)| q.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (url_decode(k), url_decode(v))).collect())
        .unwrap_or_default()
}

/// Geänderter Inhalt unter der bisherigen Revision oder eine, die es schon einmal gab: die anderen PCs
/// merkten nichts davon und arbeiteten auf dem alten Stand weiter. Remoteject nimmt je Upload eine neue UUID.
fn same_revision() -> &'static str {
    t("Ein geänderter Stand braucht eine neue Revision.", "A changed database needs a new revision.")
}

/// Gemeinsamer Puffer als Inhalt einer Antwort (`State::file_bytes`).
struct Shared(Arc<Vec<u8>>);

impl AsRef<[u8]> for Shared {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

fn handle(st: &mut State, req: Request, mut body: Res<Vec<u8>>) {
    let mut take_body = move || std::mem::replace(&mut body, Err(String::new()));
    let url = req.url().to_string();
    let path = url.split('?').next().unwrap_or("").to_string();
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let method = req.method().clone();
    if method == Method::Get && (path == "/" || path == "/info") {
        return start_page(st, req);
    }
    // Der Client liest "server" und "version" in `server_version` (src/server/client.rs), die
    // Update-Grenze hängt daran: Felder nur gemeinsam ändern. `otp_key`: dafür verpackt das
    // Programm das OTP-Geheimnis (`otp_server`). `account_pause`: der Server weist pausierte
    // Konten ab, vorher pausiert das Programm keines.
    if parts == ["api", "health"] {
        let otp_key = hex(&otp::box_public(&st.otp_sk));
        return reply(req, 200, json!({ "ok": true, "server": "rdpm-server", "version": env!("CARGO_PKG_VERSION"), "otp_key": otp_key, "account_pause": true }));
    }
    if parts.len() < 4 || parts[0] != "api" || parts[1] != "db" {
        return err(req, 404, "no_address", t("Unbekannte Adresse.", "Unknown address."));
    }
    let name = parts[2].to_string();
    let action = parts[3];
    if !valid_name(&name) {
        return err(req, 400, "bad_name", t("Ungültiger Datenbankname (erlaubt: Buchstaben, Ziffern, - und _).", "Invalid database name (allowed: letters, digits, - and _)."));
    }
    let now = Instant::now();
    st.used_nonces.retain(|_, until| *until > now);
    st.sessions.retain(|_, s| s.expires > now);
    // Abgelaufene Sperren: der Inhaber hat sie nicht freigegeben, kurz nicht neu sperren lassen
    // Ein Upload hält sie nur, solange er vorankommt
    let gone = |l: &Lock| l.uploading.as_ref().map_or(l.expires <= now, |u| u.too_slow(&UPLOAD_PACE));
    let expired: Vec<(String, String)> = st.locks.iter().filter(|(_, l)| gone(l)).map(|(d, l)| (d.clone(), l.user_id.clone())).collect();
    st.locks.retain(|_, l| !gone(l));
    for k in expired {
        st.lock_barred.insert(k, now + LOCK_BAR);
    }
    st.lock_barred.retain(|_, until| *until > now);
    let found = files::find(&st.cfg.data_dir, &name);
    let exists = found == files::Found::Yes;

    // ------------------------------------------------ ohne Anmeldung
    match (&method, action) {
        (Method::Get, "exists") => return reply(req, 200, json!({ "exists": exists })),
        (Method::Put, "create") => {
            // Gebremst hat schon `admit`
            let ip = client_ip(st, &req);
            if !header(&req, "X-Init-Token").map(|t| same(&t, &st.cfg.init_token)).unwrap_or(false) {
                st.log_noise(&tf("{}: Anlegen mit falschem Einrichtungscode abgelehnt", "{}: creation with a wrong setup code rejected", &[&name]));
                return err(req, 403, "bad_init_token", t("Einrichtungscode stimmt nicht.", "The setup code is wrong."));
            }
            if found == files::Found::OtherCase {
                return err(req, 409, "db_exists", t("Diese Datenbank gibt es auf dem Server schon. Groß- und Kleinschreibung allein unterscheidet zwei Namen nicht.", "This database already exists on the server. Two names cannot differ only in upper and lower case."));
            }
            if exists && header(&req, "X-Overwrite").as_deref() != Some("1") {
                return err(req, 409, "db_exists", t("Diese Datenbank gibt es auf dem Server schon.", "This database already exists on the server."));
            }
            let body = match take_body() {
                Ok(b) => b,
                Err(e) => return err(req, 413, "too_large", &e),
            };
            let tmp = st.cfg.data_dir.join(format!("{name}.upload"));
            if let Err(e) = std::fs::write(&tmp, &body) {
                return err(req, 500, "internal", &e.to_string());
            }
            let size = body.len();
            drop(body);
            let checked = verify::Db::open_upload(&tmp).and_then(|db| verify::verify_full(&db));
            if let Err(e) = checked {
                let _ = std::fs::remove_file(&tmp);
                return err(req, 422, "not_accepted", &tf("Datenbank nicht angenommen: {}", "Database not accepted: {}", &[&e]));
            }
            let rev = header(&req, "X-Revision").unwrap_or_else(|| random_hex(16));
            if !valid_revision(&rev) {
                let _ = std::fs::remove_file(&tmp);
                return err(req, 400, "bad_revision", t("Ungültige Revision.", "Invalid revision."));
            }
            if exists && (rev == st.revision(&name) || st.used_before(&name, &rev)) {
                let _ = std::fs::remove_file(&tmp);
                return err(req, 400, "same_revision", same_revision());
            }
            return match st.store(&name, &tmp, &rev, true) {
                Ok(()) => {
                    let how = if exists {
                        t("ÜBERSCHRIEBEN per Einrichtungscode (vorige Fassung unter versions)", "OVERWRITTEN with the setup code (previous version under versions)")
                    } else {
                        t("angelegt", "created")
                    };
                    st.log(&tf("{}: Datenbank {} ({} KB) von {}", "{}: database {} ({} KB) from {}", &[&name, how, &(size / 1024).to_string(), &ip.to_string()]));
                    reply(req, 200, json!({ "revision": rev }))
                }
                Err(e) => err(req, 500, "internal", &e),
            };
        }
        _ => {}
    }
    if !exists {
        return err(req, 404, "no_db", t("Diese Datenbank gibt es auf dem Server nicht.", "This database does not exist on the server."));
    }
    // Bremse je Adresse und Konto (bei session aus dem Body, der wird dafür vorab gelesen)
    let mut session_body: Option<Vec<u8>> = None;
    let mut login_first = true;
    if matches!(action, "login-info" | "challenge" | "session") {
        let ip = client_ip(st, &req);
        let q = query(&url);
        let key = match action {
            "login-info" => format!("name:{}", q.get("user").cloned().unwrap_or_default()),
            "challenge" => format!("id:{}", q.get("user_id").cloned().unwrap_or_default()),
            _ => {
                let b = take_body().unwrap_or_default();
                let v: serde_json::Value = serde_json::from_slice(&b).unwrap_or_default();
                session_body = Some(b);
                format!("session:{}", v["user_id"].as_str().unwrap_or(""))
            }
        };
        let gate = st.allow_login(ip, &key);
        login_first = gate.first;
        if !gate.ok {
            if gate.note {
                st.log_noise(&tf("{}: zu viele Anmeldeversuche von {}", "{}: too many sign-in attempts from {}", &[&name, &ip.to_string()]));
            }
            return err(req, 429, "too_many_logins", t("Zu viele Anmeldeversuche. Bitte eine Minute warten.", "Too many sign-in attempts. Please wait a minute."));
        }
    }
    // Alles andere braucht eine Sitzung dieser DB: das prüfen, bevor die Datei gelesen wird
    // (sonst ließe jede Anfrage ohne Konto den Server die ganze DB einlesen)
    else {
        let token = header(&req, "Authorization").and_then(|h| h.strip_prefix("Bearer ").map(|s| s.trim().to_string())).unwrap_or_default();
        if !st.sessions.get(&token).map(|s| s.db == name).unwrap_or(false) {
            return err(req, 401, "not_logged_in", t("Nicht angemeldet.", "Not signed in."));
        }
    }
    let db = match st.cached_db(&name) {
        Ok(d) => d,
        Err(e) => return err(req, 500, "internal", &e),
    };
    match (&method, action) {
        (Method::Get, "login-info") => {
            let q = query(&url);
            let user = q.get("user").cloned().unwrap_or_default();
            let Some(u) = db.user_by_name(&user) else {
                // Unbekannter Name: Antwort in derselben Form wie bei einem echten Konto.
                // Die Anmeldung scheitert dann wie bei einem falschen Kennwort.
                let id = hex(&pseudo(&st.secret, "id", &name, &user, 16));
                // Wie eine echte UUIDv4: Version 4, Variante 8, 9, a oder b
                let variant = ["8", "9", "a", "b"][(pseudo(&st.secret, "variant", &name, &user, 1)[0] & 3) as usize];
                let id = format!("{}-{}-4{}-{variant}{}-{}", &id[0..8], &id[8..12], &id[13..16], &id[17..20], &id[20..32]);
                // Schlüsseldatei bei etwa jedem zehnten erfundenen Namen, wie bei echten Konten möglich
                let kf = pseudo(&st.secret, "keyfile", &name, &user, 1)[0] < 26;
                return reply(
                    req,
                    200,
                    json!({ "user_id": id, "salt": hex(&pseudo(&st.secret, "salt", &name, &user, 16)), "wrapped_sign": hex(&pseudo(&st.secret, "sign", &name, &user, 60)), "uses_keyfile": kf, "kdf": db.meta("kdf") }),
                );
            };
            let g = |k: &str| u.get(k).cloned();
            let b = |v: Option<rusqlite::types::Value>| match v {
                Some(rusqlite::types::Value::Blob(x)) => hex(&x),
                _ => String::new(),
            };
            let t = |v: Option<rusqlite::types::Value>| match v {
                Some(rusqlite::types::Value::Text(x)) => x,
                _ => String::new(),
            };
            let uses_keyfile = matches!(g("uses_keyfile"), Some(rusqlite::types::Value::Integer(1)));
            return reply(
                req,
                200,
                json!({ "user_id": t(g("id")), "salt": b(g("salt")), "wrapped_sign": b(g("wrapped_sign")), "uses_keyfile": uses_keyfile, "kdf": db.meta("kdf") }),
            );
        }
        (Method::Get, "challenge") => {
            let q = query(&url);
            let uid = q.get("user_id").cloned().unwrap_or_default();
            return reply(req, 200, json!({ "nonce": st.challenge(&name, &uid) }));
        }
        (Method::Post, "session") => {
            let body = session_body.take().unwrap_or_default();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            let uid = v["user_id"].as_str().unwrap_or("").to_string();
            let nonce = v["nonce"].as_str().unwrap_or("").to_string();
            let sig = unhex(v["sig"].as_str().unwrap_or("")).unwrap_or_default();
            if !st.challenge_ok(&name, &uid, &nonce) {
                return err(req, 401, "login_expired", t("Anmeldung abgelaufen, bitte erneut versuchen.", "The sign-in has expired, please try again."));
            }
            let (_, latest) = db.trusted_keys();
            // Dieselbe Nachricht signiert der Client bei der Anmeldung (src/server/)
            let msg = format!("rdpm-auth|{name}|{nonce}");
            let ok = verify::verify_sig(latest.get(&uid).map_or(no_account_key(), |pk| pk), msg.as_bytes(), &sig);
            let key = latest.get(&uid).cloned().unwrap_or_default();
            let username = db.user(&uid).and_then(|u| match u.get("username") {
                Some(rusqlite::types::Value::Text(s)) => Some(s.clone()),
                _ => None,
            });
            if !ok || username.is_none() {
                // Einmal je Minute und Konto reicht im Log (danach greift die Bremse und meldet sich)
                if login_first {
                    let shown: String = uid.chars().take(64).collect();
                    st.log_noise(&tf("{}: Anmeldung abgelehnt (Benutzer-ID {})", "{}: sign-in rejected (user ID {})", &[&name, &shown]));
                }
                return err(req, 401, "bad_login", t("Benutzername, Kennwort oder Schlüsseldatei ist falsch.", "The user name, password or key file is wrong."));
            }
            // Gültig signiert: diese Challenge gilt kein zweites Mal
            st.used_nonces.insert(nonce.clone(), now + Duration::from_secs(70));
            if let Some(why) = db.refusal(&uid) {
                return err(req, 403, why.id(), &tf("Dieses Benutzerkonto ist {}. Bitte an einen Administrator wenden.", "This user account is {}. Please contact an administrator.", &[why.word()]));
            }
            let username = username.unwrap_or_default();
            // Zweiter Faktor: Code (oder Ticket einer früheren Anmeldung mit Code) vor der Sitzung
            let otp_blob = match db.user(&uid).and_then(|u| u.get("otp_server").cloned()) {
                None | Some(rusqlite::types::Value::Null) => None,
                Some(rusqlite::types::Value::Blob(b)) if !b.is_empty() => Some(b),
                // Leer oder kein Blob schreibt kein Programm: nicht prüfbar heißt keine Sitzung
                _ => return err(req, 403, "otp_unreadable", t("Die OTP-Daten am Server sind nicht lesbar. Ein Administrator muss OTP für dieses Konto zurücksetzen.", "The OTP data on the server cannot be read. An administrator has to reset OTP for this account.")),
            };
            let mut new_ticket = None;
            if let Some(blob) = otp_blob {
                let key = (name.clone(), uid.clone());
                match otp::open_stored(&st.otp_sk, &uid, &blob) {
                    // Nicht prüfbar heißt: keine Sitzung (fail closed). Sonst reichte nach einem
                    // verlorenen server-secret.bin das Kennwort allein.
                    otp::Stored::OtherKey => {
                        st.log(&tf(
                            "{}: OTP von {} nicht prüfbar (anderer Server-Schlüssel), Anmeldung abgelehnt",
                            "{}: OTP of {} cannot be checked (different server key), sign-in rejected",
                            &[&name, &username],
                        ));
                        return err(req, 403, "otp_other_key", t("Der OTP-Code lässt sich am Server nicht prüfen (Server-Schlüssel geändert). Der Betreiber des Servers muss dafür einmal 'remoteject-server --otp-reset' ausführen (siehe LIESMICH-SERVER).", "The server cannot check the OTP code (server key changed). The operator of the server has to run 'remoteject-server --otp-reset' once (see the manual of the server)."));
                    }
                    otp::Stored::Broken => return err(req, 403, "otp_unreadable", t("Die OTP-Daten am Server sind nicht lesbar. Ein Administrator muss OTP für dieses Konto zurücksetzen.", "The OTP data on the server cannot be read. An administrator has to reset OTP for this account.")),
                    otp::Stored::Totp(totp) => {
                        let unix = unix_now();
                        let ticket = v["otp_ticket"].as_str().unwrap_or("");
                        // Mit gültigem Ticket ohne Code und ohne neues Ticket: die 7 Tage zählen
                        // ab der letzten Anmeldung mit Code
                        if !otp::ticket_ok(&st.secret, &name, &uid, &blob, unix, ticket) {
                            if let Some((since, n)) = st.otp_fails.get(&key) {
                                if *n >= OTP_MAX_FAILS && now.duration_since(*since) < OTP_LOCK {
                                    return err(req, 429, "otp_locked", t("Zu viele falsche OTP-Codes. Bitte bis zu 5 Minuten warten.", "Too many wrong OTP codes. Please wait up to 5 minutes."));
                                }
                            }
                            let code = v["otp"].as_str().unwrap_or("").trim().to_string();
                            if code.is_empty() {
                                // In jeder Sprache genau dieser Text: der Client fragt daraufhin den Code ab
                                return err(req, 401, "need_otp", "OTP_NOETIG");
                            }
                            let used = st.otp_used.get(&key).copied().unwrap_or(0);
                            match totp.check(&code, unix, used) {
                                Some(step) => {
                                    st.otp_used.insert(key.clone(), step);
                                    st.otp_fails.remove(&key);
                                }
                                None if totp.check(&code, unix, 0).is_some() => {
                                    return err(req, 401, "otp_used", t("Dieser OTP-Code wurde schon benutzt. Bitte den nächsten abwarten.", "This OTP code has already been used. Please wait for the next one."));
                                }
                                None => {
                                    let fresh = st.otp_fails.get(&key).map(|(s, _)| now.duration_since(*s) >= OTP_LOCK).unwrap_or(true);
                                    if fresh {
                                        st.otp_fails.insert(key.clone(), (now, 0));
                                    }
                                    st.otp_fails.get_mut(&key).expect("eben angelegt").1 += 1;
                                    st.log(&tf("{}: falscher OTP-Code für {}", "{}: wrong OTP code for {}", &[&name, &username]));
                                    return err(req, 401, "bad_otp", t("Der OTP-Code stimmt nicht.", "The OTP code is wrong."));
                                }
                            }
                            new_ticket = Some(otp::ticket(&st.secret, &name, &uid, &blob, unix));
                        }
                    }
                }
            }
            let token = random_hex(32);
            st.log(&tf("{}: {} angemeldet", "{}: {} signed in", &[&name, &username]));
            // Für die Benutzerverwaltung; scheitert das, gilt die Anmeldung trotzdem
            let mut logins = files::logins(&st.cfg.data_dir, &name);
            logins.retain(|id, _| db.user(id).is_some());
            logins.insert(uid.clone(), unix_now());
            if let Err(e) = files::save_logins(&st.cfg.data_dir, &name, &logins) {
                st.log(&tf("{}: Zeitpunkt der Anmeldung nicht gespeichert: {}", "{}: time of the sign-in not saved: {}", &[&name, &e.to_string()]));
            }
            st.sessions.insert(token.clone(), Session { db: name.clone(), user_id: uid, username: username.clone(), expires: now + SESSION_TTL, key });
            return reply(req, 200, json!({ "token": token, "username": username, "otp_ticket": new_ticket }));
        }
        _ => {}
    }

    // ------------------------------------------------ mit Anmeldung
    let token = header(&req, "Authorization").and_then(|h| h.strip_prefix("Bearer ").map(|s| s.trim().to_string())).unwrap_or_default();
    let Some(sess) = st.sessions.get(&token).filter(|s| s.db == name) else { return err(req, 401, "not_logged_in", t("Nicht angemeldet.", "Not signed in.")) };
    let (uid, uname) = (sess.user_id.clone(), sess.username.clone());
    if let Some(why) = db.refusal(&uid) {
        st.sessions.remove(&token);
        return err(req, 403, why.id(), &tf("Dieses Benutzerkonto ist {}.", "This user account is {}.", &[why.word()]));
    }
    if db.trusted_keys().1.get(&uid) != st.sessions.get(&token).map(|s| &s.key) {
        st.sessions.remove(&token);
        return err(req, 401, "session_ended", t("Anmeldung abgelaufen (Kennwort geändert oder zurückgesetzt).", "The sign-in has expired (password changed or reset)."));
    }
    match (&method, action) {
        (Method::Get, "revision") => reply(req, 200, json!({ "revision": st.revision(&name) })),
        // Wer wann zuletzt da war, geht nur Administratoren etwas an. Ältere Server antworten 404,
        // das Programm zeigt dann keine Zeiten (`last_logins` in src/server/client.rs)
        (Method::Get, "logins") => {
            if db.role(&uid) != "admin" {
                return err(req, 403, "admins_only", t("Nur für Administratoren.", "Administrators only."));
            }
            reply(req, 200, json!({ "logins": files::logins(&st.cfg.data_dir, &name) }))
        }
        (Method::Get, "file") => match st.file_bytes(&name) {
            Ok(bytes) => {
                let len = bytes.len();
                let mut r = Response::new(tiny_http::StatusCode(200), vec![], std::io::Cursor::new(Shared(bytes)), Some(len), None);
                r.add_header(Header::from_bytes("Content-Type", "application/octet-stream").expect("Header"));
                harden(&mut r, true);
                r.add_header(Header::from_bytes("X-Revision", st.revision(&name)).expect("Header"));
                send(req, r);
            }
            Err(e) => err(req, 500, "internal", &e.to_string()),
        },
        // Frühere Fassungen, aus denen das Programm einzelne Einträge zurückholt. Nur Administratoren:
        // wem inzwischen ein Ordner entzogen wurde, der läse ihn sonst in einer alten Fassung weiter.
        // Ältere Server antworten 404 (`versions` in src/server/client.rs)
        (Method::Get, "versions") => {
            if db.role(&uid) != "admin" {
                return err(req, 403, "admins_only", t("Nur für Administratoren.", "Administrators only."));
            }
            let dir = st.cfg.data_dir.join("versions").join(&name);
            let Some(id) = parts.get(4) else {
                let list: Vec<_> = versions::list(&dir).into_iter().map(|v| json!({ "id": v.id, "at": v.at, "size": v.size })).collect();
                return reply(req, 200, json!({ "versions": list }));
            };
            match versions::path_of(&dir, id).map(std::fs::read) {
                Some(Ok(bytes)) => {
                    st.log(&tf("{}: frühere Fassung {} an {} gegeben", "{}: earlier version {} sent to {}", &[&name, id, &uname]));
                    let mut r = Response::from_data(bytes);
                    r.add_header(Header::from_bytes("Content-Type", "application/octet-stream").expect("Header"));
                    harden(&mut r, true);
                    send(req, r);
                }
                Some(Err(e)) => err(req, 500, "internal", &e.to_string()),
                None => err(req, 410, "version_gone", t("Diese Fassung gibt es nicht mehr.", "This version no longer exists.")),
            }
        }
        // Updates für das Programm, das make-release.ps1 dem Server beilegt. Nur angemeldet: in der
        // Programmdatei steckt der Lesezugang zu den Releases. Ältere Server antworten 404, das Programm
        // sieht dann selbst bei den Releases nach (`client_file` in src/server/client.rs)
        (Method::Get, "client") => {
            let dir = st.cfg.client_dir.as_deref();
            let Some(file) = parts.get(4) else {
                return reply(req, 200, json!({ "update": dir.and_then(client::manifest) }));
            };
            match dir.and_then(|d| client::path_of(d, file)).map(std::fs::File::open) {
                Some(Ok(f)) => {
                    st.log(&tf("{}: Update {} an {} gegeben", "{}: update {} sent to {}", &[&name, file, &uname]));
                    let mut r = Response::from_file(f);
                    r.add_header(Header::from_bytes("Content-Type", "application/octet-stream").expect("Header"));
                    harden(&mut r, true);
                    send(req, r);
                }
                Some(Err(e)) => err(req, 500, "internal", &e.to_string()),
                None => err(req, 410, "client_gone", t("Diese Programmdatei liegt nicht auf dem Server.", "This program file is not on the server.")),
            }
        }
        (Method::Post, "lock") => {
            let reader = db.role(&uid) == "reader";
            if let Some(l) = st.locks.get(&name) {
                // Ein Leser braucht die Sperre nur kurz: hält er sie länger, übernimmt sie, wer
                // wirklich speichern will (sonst könnte ein Leser alle anderen blockieren)
                let preempt = l.reader && !reader && now.duration_since(l.since) > READER_LOCK && l.uploading.is_none();
                if l.user_id != uid && !preempt {
                    return reply(req, 423, json!({ "holder": l.username }));
                }
                if preempt {
                    st.log(&tf("{}: Sperre von {} (Leser) an {} übergeben", "{}: lock of {} (reader) handed over to {}", &[&name, &l.username, &uname]));
                    st.locks.insert(name.clone(), Lock { user_id: uid, username: uname, expires: now + LOCK_TTL, since: now, reader, uploading: None });
                    return reply(req, 200, json!({}));
                }
                // Schon meine: nicht verlängern (das tut nur ein Upload)
                return reply(req, 200, json!({}));
            }
            if st.lock_barred.contains_key(&(name.clone(), uid.clone())) {
                // Kein Inhaber: der Client meldet das Sperrverbot sofort, statt auf ihn zu warten
                // (`try_lock` in src/server/client.rs erkennt `barred`)
                return reply(req, 423, json!({ "barred": true }));
            }
            st.locks.insert(name.clone(), Lock { user_id: uid, username: uname, expires: now + LOCK_TTL, since: now, reader, uploading: None });
            reply(req, 200, json!({}))
        }
        (Method::Delete, "lock") => {
            if st.locks.get(&name).map(|l| l.user_id == uid).unwrap_or(false) {
                st.locks.remove(&name);
            }
            reply(req, 200, json!({}))
        }
        (Method::Put, "file") => {
            if !st.locks.get(&name).map(|l| l.user_id == uid).unwrap_or(false) {
                return err(req, 409, "no_lock", t("Ohne Sperre kein Hochladen. Bitte erneut versuchen.", "No upload without the lock. Please try again."));
            }
            if header(&req, "X-Base-Revision").map(|b| b != st.revision(&name)).unwrap_or(false) {
                return err(req, 409, "stale", t("Die Datenbank wurde inzwischen geändert. Bitte neu laden.", "The database was changed in the meantime. Please reload."));
            }
            let body = match take_body() {
                Ok(b) => b,
                Err(e) => return err(req, 413, "too_large", &e),
            };
            let rev = header(&req, "X-Revision").unwrap_or_else(|| random_hex(16));
            if !valid_revision(&rev) {
                return err(req, 400, "bad_revision", t("Ungültige Revision.", "Invalid revision."));
            }
            let tmp = st.cfg.data_dir.join(format!("{name}.upload"));
            if let Err(e) = std::fs::write(&tmp, &body) {
                return err(req, 500, "internal", &e.to_string());
            }
            drop(body);
            let checked = verify::Db::open_upload(&tmp).and_then(|n| verify::verify_upload(&db, &n, &uid).map(|_| (verify::unchanged(&db, &n), verify::only_prefs_changed(&db, &n))));
            let (unchanged, only_prefs) = match checked {
                Ok(u) => u,
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    st.log(&tf("{}: Änderung von {} abgelehnt: {}", "{}: change by {} rejected: {}", &[&name, &uname, &e]));
                    return err(req, 403, if e.starts_with(verify::rejected()) { "rejected" } else { "" }, &e);
                }
            };
            if st.used_before(&name, &rev) {
                let _ = std::fs::remove_file(&tmp);
                return err(req, 400, "same_revision", same_revision());
            }
            if unchanged {
                // Nichts geändert: keine neue Fassung, die Datei bleibt (sonst verdrängten etwa
                // aufgeblähte Kopien die echten Vorversionen). Nur die Revision folgt dem Client,
                // damit sein nächster Upload nicht als veraltet gilt.
                let _ = std::fs::remove_file(&tmp);
                st.keep_revision(&name);
                return match files::set_revision(&st.cfg.data_dir, &name, &rev) {
                    Ok(()) => reply(req, 200, json!({ "revision": rev })),
                    Err(e) => err(req, 500, "internal", &e.to_string()),
                };
            }
            if rev == st.revision(&name) {
                let _ = std::fs::remove_file(&tmp);
                return err(req, 400, "same_revision", same_revision());
            }
            // Nur persönliche Einstellungen: ohne Vorversion, verloren geht nur ein Stand, der sich
            // allein in `user_prefs` vom neuen unterscheidet
            match st.store(&name, &tmp, &rev, !only_prefs) {
                Ok(()) => {
                    if let Some(l) = st.locks.get_mut(&name) {
                        l.expires = now + LOCK_TTL;
                    }
                    reply(req, 200, json!({ "revision": rev }))
                }
                Err(e) => err(req, 500, "internal", &e),
            }
        }
        _ => err(req, 404, "no_action", t("Unbekannte Aktion.", "Unknown action.")),
    }
}

/// Startet den Server in einem eigenen Thread, mit der üblichen Grenze für Uploads.
pub fn start(cfg: Config) -> Res<Handle> {
    start_with(cfg, DEFAULT_MAX_UPLOAD_MB << 20)
}

/// Wie `start`, `max_upload` ist der größte Upload in Bytes (`Config::max_upload`).
pub fn start_with(cfg: Config, max_upload: u64) -> Res<Handle> {
    // Ein leerer Code passte zu einem leeren X-Init-Token: dann könnte jeder Datenbanken anlegen
    if cfg.init_token.trim().is_empty() {
        return Err(t("Kein Einrichtungscode gesetzt.", "No setup code set.").into());
    }
    std::fs::create_dir_all(&cfg.data_dir).map_err(|e| format!("{}: {e}", cfg.data_dir.display()))?;
    // Vor allem anderen: ohne gültiges Geheimnis gar nicht erst starten
    let secret = load_or_create_secret(&cfg.data_dir)?;
    files::recover(&cfg.data_dir)?;
    let stop = Arc::new(AtomicBool::new(false));
    let origins: tls::Origins = Arc::new(Mutex::new(HashMap::new()));
    let limits = Limits::new(&cfg);
    let (server, fingerprint, addr, front) = match &cfg.tls {
        Tls::Off => {
            let s = Server::http(&cfg.listen).map_err(|e| e.to_string())?;
            let addr = s.server_addr().to_ip().ok_or(t("Keine IP-Adresse", "No IP address"))?;
            (s, None, addr, None)
        }
        Tls::Auto | Tls::Files { .. } => {
            let (cert, key, fp) = match &cfg.tls {
                Tls::Files { cert, key } => read_cert(cert, key)?,
                _ => load_or_create_cert(&cfg.data_dir, &cfg.hostname)?,
            };
            // TLS macht der Server selbst (rustls 0.23), tiny_http läuft intern ohne TLS
            let tls_cfg = tls::config(&cert, &key)?;
            let inner = Server::http("127.0.0.1:0").map_err(|e| e.to_string())?;
            let internal = inner.server_addr().to_ip().ok_or(t("Keine IP-Adresse", "No IP address"))?;
            let listener = std::net::TcpListener::bind(&cfg.listen).map_err(|e| format!("{}: {e}", cfg.listen))?;
            let addr = listener.local_addr().map_err(|e| e.to_string())?;
            let front = tls::serve(listener, internal, tls_cfg, origins.clone(), stop.clone(), limits);
            (inner, Some(fp), addr, Some(front))
        }
    };
    // Mit Reserve: über der Grenze für Anfragen gibt es noch die Antwort `busy`
    server.limit_connections(limits.total * 2);
    let server = Arc::new(server);
    let (s2, stop2) = (server.clone(), stop.clone());
    restrict_existing(&cfg.data_dir);
    HSTS.store(!matches!(cfg.tls, Tls::Off), Ordering::Relaxed);
    let trusted = trusted_proxies(&cfg.trusted_proxy);
    let otp_sk = otp::box_secret(&secret);
    let state = Arc::new(Mutex::new(State {
        cfg,
        used_nonces: HashMap::new(),
        trusted,
        max_upload,
        db_cache: HashMap::new(),
        file_cache: HashMap::new(),
        sessions: HashMap::new(),
        locks: HashMap::new(),
        secret,
        rate: HashMap::new(),
        rate_swept: Instant::now(),
        otp_sk,
        otp_used: HashMap::new(),
        otp_fails: HashMap::new(),
        lock_barred: HashMap::new(),
        origins: origins.clone(),
        noise: (Instant::now(), 0),
    }));
    let counts: Arc<Mutex<HashMap<std::net::IpAddr, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    #[cfg(test)]
    let test_state = state.clone();
    let thread = std::thread::spawn(move || {
        while !stop2.load(Ordering::SeqCst) {
            match s2.recv() {
                // Je Anfrage ein Thread: der Body wird gelesen, bevor der gemeinsame Zustand
                // gesperrt wird. Ein Client, der nicht fertig sendet, hält nur seinen Thread auf.
                // Die Verarbeitung selbst bleibt seriell (keine überholenden Schreibvorgänge).
                Ok(mut req) => {
                    let ip = real_ip(&origins, &req);
                    let Some(slot) = Slot::take(&counts, tls::slot_ip(ip), limits) else {
                        err(req, 503, "busy", t("Zu viele gleichzeitige Verbindungen.", "Too many connections at the same time."));
                        continue;
                    };
                    let state = state.clone();
                    let busy = Busy::new();
                    // Geht kein Thread mehr, fällt nur diese Anfrage weg (statt Panik im Annahme-Thread)
                    let _ = std::thread::Builder::new().spawn(move || {
                        let _slot = slot;
                        let admitted = admit(&mut state.lock().unwrap_or_else(|p| p.into_inner()), &req);
                        let (limit, uploading) = match admitted {
                            Admit::Small => (MAX_SMALL_BODY, None),
                            Admit::Create(limit) => (limit, None),
                            Admit::File(limit, name, up) => (limit, Some((name, up))),
                            Admit::TooMany => {
                                req.read_within(DISCARD);
                                return err(req, 429, "too_many_tries", t("Zu viele Versuche. Bitte eine Minute warten.", "Too many attempts. Please wait a minute."));
                            }
                            Admit::Running => {
                                req.read_within(DISCARD);
                                return err(req, 409, "upload_running", t("Für diese Datenbank läuft schon ein Hochladen. Bitte erneut versuchen.", "An upload for this database is already running. Please try again."));
                            }
                        };
                        // Beim Anhalten wartet der Server auf Uploads, nicht auf Clients, die eine
                        // kleine Anfrage nie zu Ende senden
                        let large = limit != MAX_SMALL_BODY;
                        let busy = large.then_some(busy);
                        if large {
                            req.read_stall(UPLOAD_STALL);
                        }
                        let body = read_body(req.as_reader(), limit, uploading.as_ref().map(|(_, u)| (&**u, &UPLOAD_PACE)));
                        if body.is_err() {
                            req.read_within(DISCARD);
                        }
                        let _busy = busy.unwrap_or_else(Busy::new);
                        let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                        // Noch die Sperre dieses Uploads? Sonst hat sie inzwischen jemand anderes
                        let mine = |l: &Lock, up: &Arc<Upload>| l.uploading.as_ref().is_some_and(|u| Arc::ptr_eq(u, up));
                        if let (Some((name, up)), Err(e)) = (&uploading, &body) {
                            if e == too_slow_text() {
                                // Sperre weg, und wie nach einer abgelaufenen kurz keine neue
                                if st.locks.get(name).is_some_and(|l| mine(l, up)) {
                                    let l = st.locks.remove(name).expect("eben geprüft");
                                    st.log(&tf("{}: Hochladen von {} abgebrochen, zu langsam", "{}: upload by {} cancelled, too slow", &[name, &l.username]));
                                    st.lock_barred.insert((name.clone(), l.user_id), Instant::now() + LOCK_BAR);
                                }
                                return err(req, 408, "too_slow", too_slow_text());
                            }
                        }
                        // Auch nach einem Absturz darin endet der Upload, sonst wäre die Datenbank bis zum
                        // Neustart gesperrt
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(&mut st, req, body)));
                        // Upload vorbei (angenommen oder nicht): Sperre läuft wieder normal
                        if let Some((name, up)) = uploading {
                            if let Some(l) = st.locks.get_mut(&name).filter(|l| mine(l, &up)) {
                                l.uploading = None;
                                l.expires = l.expires.max(Instant::now() + LOCK_TTL);
                            }
                        }
                    });
                }
                Err(_) => break,
            }
        }
    });
    Ok(Handle {
        addr,
        fingerprint,
        stop,
        server,
        thread: Some(thread),
        front,
        #[cfg(test)]
        state: test_state,
    })
}

/// Einrichtungscode: aus `REMOTEJECT_INIT_TOKEN`, sonst aus `edition::SETUP_FILE` im Datenordner,
/// sonst beim ersten Start erzeugt und dort abgelegt. Lässt er sich nicht lesen oder ablegen, ist
/// das ein Fehler: sonst gälte nach jedem Start still ein anderer Code als der in der Datei.
pub fn init_token(data_dir: &Path) -> Res<String> {
    if let Some(t) = var("REMOTEJECT_INIT_TOKEN") {
        return Ok(t.trim().to_string());
    }
    stored_token(&data_dir.join(edition::SETUP_FILE))
}

fn stored_token(p: &Path) -> Res<String> {
    match std::fs::read(p) {
        Ok(b) => {
            // Von Hand bearbeitet kann die Datei auch UTF-16 oder einen BOM haben
            let t = conf::decode(&b).map_err(|e| {
                tf(
                    "Einrichtungscode in {} nicht lesbar ({}). Datei als UTF-8 speichern oder löschen, dann entsteht ein neuer.",
                    "The setup code in {} cannot be read ({}). Save the file as UTF-8, or delete it to get a new one.",
                    &[&p.display().to_string(), &e],
                )
            })?;
            if !t.trim().is_empty() {
                return Ok(t.trim().to_string());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(tf("Einrichtungscode in {} nicht lesbar: {}", "The setup code in {} cannot be read: {}", &[&p.display().to_string(), &e.to_string()])),
    }
    let t = random_hex(12);
    write_private(p, t.as_bytes())
        .map_err(|e| tf("Einrichtungscode lässt sich nicht in {} ablegen: {}", "The setup code cannot be stored in {}: {}", &[&p.display().to_string(), &e.to_string()]))?;
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use crate::verify::tests::{admin_key, audit, edit, prefs_row_with, team, ADMIN, DB_ID};

    /// Zertifikat und Schlüssel für einen Test, beide als PEM.
    pub(crate) fn self_signed() -> (String, String) {
        let ck = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        (ck.cert.pem(), ck.key_pair.serialize_pem())
    }

    /// Schickt `bytes` und liest bis zum Ende der Verbindung; schließt der Server nicht, scheitert der Test.
    fn raw(addr: SocketAddr, bytes: &[u8]) -> String {
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let _ = c.write_all(bytes);
        let mut out = vec![];
        if let Err(e) = c.read_to_end(&mut out) {
            assert!(!matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut), "Verbindung bleibt offen: {}", String::from_utf8_lossy(&out));
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    use ed25519_dalek::Signer;

    /// Laufender Testserver mit Daten unter `temp_dir()`; beim Drop angehalten und weggeräumt.
    struct TestServer {
        h: Option<Handle>,
        dir: PathBuf,
    }

    impl std::ops::Deref for TestServer {
        type Target = Handle;
        fn deref(&self) -> &Handle {
            self.h.as_ref().expect("Server läuft")
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            if let Some(h) = self.h.take() {
                h.stop();
            }
            // Antwort-Threads schreiben eventuell noch ins Log: kurz nachfassen
            for _ in 0..40 {
                if std::fs::remove_dir_all(&self.dir).is_ok() || !self.dir.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    fn start_test(name: &str) -> TestServer {
        let dir = std::env::temp_dir().join(format!("remoteject-server-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = Config { data_dir: dir.clone(), listen: "127.0.0.1:0".into(), tls: Tls::Off, init_token: "x".into(), keep_versions: 2, per_ip: DEFAULT_PER_IP, hostname: "rdpm".into(), trusted_proxy: vec![], client_dir: Some(dir.join("client")) };
        TestServer { h: Some(start(cfg).unwrap()), dir }
    }

    fn get(addr: SocketAddr, path: &str) -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    /// Rohe HTTP-Anfrage mit Body; liefert Statuscode, Kopfzeilen und Body der Antwort.
    fn call(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> (u16, String, Vec<u8>) {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut head = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body).unwrap();
        let mut out = vec![];
        let _ = s.read_to_end(&mut out);
        let split = out.windows(4).position(|w| w == b"\r\n\r\n").expect("Antwort ohne Kopf");
        let head = String::from_utf8_lossy(&out[..split]).to_string();
        let code = head.get(9..12).and_then(|c| c.parse().ok()).unwrap_or(0);
        let mut body = out[split + 4..].to_vec();
        // Große Antworten (die Datenbank) schickt tiny_http in Stücken
        if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            let (mut rest, mut plain) = (&body[..], vec![]);
            while let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") {
                let n = usize::from_str_radix(String::from_utf8_lossy(&rest[..eol]).trim(), 16).expect("Stücklänge");
                if n == 0 {
                    break;
                }
                plain.extend_from_slice(&rest[eol + 2..eol + 2 + n]);
                rest = &rest[eol + 2 + n + 2..];
            }
            body = plain;
        }
        (code, head, body)
    }

    fn json(b: &[u8]) -> serde_json::Value {
        serde_json::from_slice(b).unwrap_or_else(|_| panic!("kein JSON: {}", String::from_utf8_lossy(b)))
    }

    #[test]
    fn health_names_remoteject_server() {
        let s = start_test("health");
        let (code, _, body) = call(s.addr, "GET", "/api/health", &[], b"");
        assert_eq!(code, 200);
        let v = json(&body);
        assert_eq!(v["ok"], true);
        assert_eq!(v["server"], "rdpm-server");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    }

    /// `otp_key` in `/api/health`: öffentlicher X25519-Schlüssel aus server-secret.bin
    /// (`sha256("rdpm-otp-box", …)`), 32 Byte als Hex.
    #[test]
    fn health_reports_otp_key() {
        let s = start_test("otpkey");
        let v = json(&call(s.addr, "GET", "/api/health", &[], b"").2);
        let key = v["otp_key"].as_str().unwrap_or_else(|| panic!("ohne otp_key: {v}"));
        assert!(key.len() == 64 && key.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{key}");
        let secret = std::fs::read(s.dir.join("server-secret.bin")).unwrap();
        assert_eq!(key, hex(&otp::box_public(&otp::box_secret(&secret))));
        // Gleicher Datenordner, gleicher Schlüssel (sonst passte kein otp_server nach einem Neustart)
        let cfg = Config { data_dir: s.dir.clone(), listen: "127.0.0.1:0".into(), tls: Tls::Off, init_token: "x".into(), keep_versions: 2, per_ip: DEFAULT_PER_IP, hostname: "rdpm".into(), trusted_proxy: vec![], client_dir: None };
        let second = start(cfg).unwrap();
        let again = json(&call(second.addr, "GET", "/api/health", &[], b"").2);
        second.stop();
        assert_eq!(again["otp_key"], v["otp_key"]);
    }

    /// TOTP-Geheimnis der OTP-Tests (RFC 6238, SHA1, 6 Stellen, 30 s).
    const OTP_KEY: &[u8] = b"12345678901234567890";

    /// Legt `team` mit OTP für den Admin an: `otp_server` für den Schlüssel dieses Servers.
    fn team_with_otp(s: &TestServer, name: &str) -> crate::verify::tests::TmpDb {
        let v = json(&call(s.addr, "GET", "/api/health", &[], b"").2);
        let pk: [u8; 32] = unhex(v["otp_key"].as_str().unwrap()).unwrap().try_into().unwrap();
        let blob = crate::otp::tests::client_blob(&pk, ADMIN, 0, 6, 30, OTP_KEY, b"rdpm-box");
        let db = edit(&team(name), &format!("{name}-otp"), |c| {
            c.execute("UPDATE users SET otp_secret = x'01', otp_server = ?1 WHERE id = ?2", rusqlite::params![blob, ADMIN]).unwrap();
        });
        let (code, _, body) = call(s.addr, "PUT", "/api/db/team/create", &[("X-Init-Token", "x"), ("X-Revision", "r1")], &std::fs::read(&*db).unwrap());
        assert_eq!(code, 200, "{}", String::from_utf8_lossy(&body));
        db
    }

    /// Anmeldung des Admins mit frischer Challenge; `extra` kommt in den Body (`otp`, `otp_ticket`).
    fn admin_session(s: &TestServer, extra: serde_json::Value) -> (u16, serde_json::Value) {
        let nonce = json(&call(s.addr, "GET", &format!("/api/db/team/challenge?user_id={ADMIN}"), &[], b"").2)["nonce"].as_str().unwrap().to_string();
        let sig = admin_key().sign(format!("rdpm-auth|team|{nonce}").as_bytes()).to_bytes();
        let mut body = serde_json::json!({ "user_id": ADMIN, "nonce": nonce, "sig": hex(&sig) });
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            body[k] = v;
        }
        let (code, _, b) = call(s.addr, "POST", "/api/db/team/session", &[("Content-Type", "application/json")], body.to_string().as_bytes());
        (code, json(&b))
    }

    /// Die Codes um jetzt (eine Periode davor, jetzt, danach) und einer, der zu keinem passt.
    fn otp_codes(s: &TestServer) -> (String, Vec<String>, String) {
        let sk = s.state.lock().unwrap().otp_sk;
        let pk = otp::box_public(&sk);
        let otp::Stored::Totp(t) = otp::open_stored(&sk, ADMIN, &crate::otp::tests::client_blob(&pk, ADMIN, 0, 6, 30, OTP_KEY, b"rdpm-box")) else { panic!("Blob") };
        let step = unix_now() / 30;
        let near: Vec<String> = [step - 1, step, step + 1].iter().map(|s| t.code_at_step(*s)).collect();
        let wrong = (0..1000).map(|i| format!("{:06}", (i * 7919) % 1_000_000)).find(|c| !near.contains(c)).unwrap();
        (t.code_at_step(step), near, wrong)
    }

    /// Konto mit `otp_server`: ohne Code `OTP_NOETIG`, falscher Code abgelehnt, richtiger Code
    /// gibt ein Ticket, derselbe Code gilt kein zweites Mal, das Ticket allein reicht (ohne
    /// neues), fünf Fehlversuche sperren fünf Minuten.
    #[test]
    fn session_requires_otp_code() {
        let s = start_test("otpsession");
        let _db = team_with_otp(&s, "server-otpsession");
        let (code, v) = admin_session(&s, serde_json::json!({}));
        assert_eq!((code, v["error"].as_str()), (401, Some("OTP_NOETIG")), "{v}");
        let (now, _, wrong) = otp_codes(&s);
        let (code, v) = admin_session(&s, serde_json::json!({ "otp": wrong }));
        assert_eq!((code, v["error"].as_str()), (401, Some("Der OTP-Code stimmt nicht.")), "{v}");
        // Leerzeichen im Code stören nicht (der Client zeigt ihn in Gruppen)
        let spaced = format!("{} {}", &now[..3], &now[3..]);
        let (code, v) = admin_session(&s, serde_json::json!({ "otp": spaced }));
        assert_eq!(code, 200, "{v}");
        let ticket = v["otp_ticket"].as_str().unwrap_or_else(|| panic!("ohne Ticket: {v}")).to_string();
        let (exp, _) = ticket.split_once('.').unwrap();
        let left = exp.parse::<u64>().unwrap().saturating_sub(unix_now());
        assert!((7 * 24 * 3600 - 60..=7 * 24 * 3600).contains(&left), "Ticket gilt 7 Tage: {left}");
        let (code, v) = admin_session(&s, serde_json::json!({ "otp": now }));
        assert_eq!(code, 401, "derselbe Code zweimal: {v}");
        assert!(v["error"].as_str().unwrap().contains("schon benutzt"), "{v}");
        // Ticket allein: Sitzung ohne Code und ohne neues Ticket (die 7 Tage verlängern sich nicht)
        let (code, v) = admin_session(&s, serde_json::json!({ "otp_ticket": ticket }));
        assert_eq!(code, 200, "{v}");
        assert!(v["otp_ticket"].is_null(), "neues Ticket: {v}");
        assert!(v["token"].as_str().is_some_and(|t| t.len() == 64), "{v}");
        // Ein verändertes Ticket gilt nicht
        let forged = format!("{}{}", &ticket[..ticket.len() - 1], if ticket.ends_with('0') { '1' } else { '0' });
        assert_eq!(admin_session(&s, serde_json::json!({ "otp_ticket": forged })).1["error"], "OTP_NOETIG");
        // Fünf Fehlversuche, dann ist fünf Minuten Schluss (auch mit gültigem Code)
        for i in 0..5 {
            let (code, v) = admin_session(&s, serde_json::json!({ "otp": wrong }));
            assert_eq!(code, 401, "Versuch {i}: {v}");
        }
        let (_, near, _) = otp_codes(&s);
        let (code, v) = admin_session(&s, serde_json::json!({ "otp": near[2] }));
        assert_eq!(code, 429, "{v}");
        // Das Ticket gilt weiter (es ist schon ein geprüfter Code)
        assert_eq!(admin_session(&s, serde_json::json!({ "otp_ticket": ticket })).0, 200);
        // Gesperrt wird je (Datenbank, Konto): abgelaufen geht es wieder
        let past = Instant::now().checked_sub(OTP_LOCK).unwrap();
        s.state.lock().unwrap().otp_fails.get_mut(&("team".to_string(), ADMIN.to_string())).expect("Fehlversuche").0 = past;
        let (code, v) = admin_session(&s, serde_json::json!({ "otp": near[2] }));
        assert_eq!(code, 200, "{v}");
    }

    /// Abgelaufene Fehlversuche verschwinden mit dem Aufräumen der Login-Bremse, auch für Konten,
    /// die sich nie wieder anmelden; laufende bleiben.
    #[test]
    fn expired_otp_fails_are_swept() {
        let s = start_test("otpsweep");
        let _db = team_with_otp(&s, "server-otpsweep");
        let past = Instant::now().checked_sub(OTP_LOCK + Duration::from_secs(1)).unwrap();
        {
            let mut st = s.state.lock().unwrap();
            st.otp_fails.insert(("alt".to_string(), "weg".to_string()), (past, 3));
            st.otp_fails.insert(("neu".to_string(), "bleibt".to_string()), (Instant::now(), 2));
            st.rate_swept = past;
        }
        // Irgendeine Anmeldeanfrage stößt das Aufräumen an
        let _ = admin_session(&s, serde_json::json!({}));
        let st = s.state.lock().unwrap();
        assert!(!st.otp_fails.contains_key(&("alt".to_string(), "weg".to_string())), "abgelaufen: weg");
        assert!(st.otp_fails.contains_key(&("neu".to_string(), "bleibt".to_string())), "laufend: bleibt");
    }

    /// `--otp-reset`: leert `otp_server` (alle oder je Konto, Name ohne Groß/Klein); danach meldet
    /// sich das Konto ohne Code an. Ein Blob für einen anderen Server-Schlüssel sperrt bis dahin.
    #[test]
    fn otp_neu_clears_server_otp() {
        let s = start_test("otpneu");
        let _db = team_with_otp(&s, "server-otpneu");
        let file = s.dir.join("team.rdpdb");
        assert_eq!(admin_session(&s, serde_json::json!({})).1["error"], "OTP_NOETIG");
        // server-secret.bin neu: der Blob passt nicht mehr, Anmeldung mit Hinweis auf --otp-reset
        s.state.lock().unwrap().otp_sk = otp::box_secret(&[9u8; 32]);
        let (code, v) = admin_session(&s, serde_json::json!({ "otp": "123456" }));
        assert_eq!(code, 403, "{v}");
        assert!(v["error"].as_str().unwrap().contains("--otp-reset"), "{v}");
        assert_eq!(clear_server_otp(&file, &["niemand".to_string()]).unwrap(), 0);
        assert_eq!(clear_server_otp(&file, &["ADMIN".to_string()]).unwrap(), 1);
        assert_eq!(clear_server_otp(&file, &[]).unwrap(), 0, "schon leer");
        let left: Option<Vec<u8>> =
            rusqlite::Connection::open(&file).unwrap().query_row("SELECT otp_server FROM users WHERE id = ?1", [ADMIN], |r| r.get(0)).unwrap();
        assert!(left.is_none());
        // Wie nach einem Neustart: die Datei frisch einlesen
        s.state.lock().unwrap().db_cache.clear();
        let (code, v) = admin_session(&s, serde_json::json!({}));
        assert_eq!(code, 200, "{v}");
        assert!(v["otp_ticket"].is_null(), "{v}");
        assert!(clear_server_otp(&s.dir.join("gibtsnicht.rdpdb"), &[]).is_err(), "legt keine Datei an");
    }

    /// `--otp-reset` ändert die Datei, also auch die Revision: sonst holten die PCs sie nicht neu,
    /// und jeder Upload mit den alten `otp_server` anderer Konten würde abgelehnt. Ohne Änderung
    /// bleibt die Revision.
    #[test]
    fn otp_neu_sets_new_revision() {
        let s = start_test("otpneurev");
        let _db = team_with_otp(&s, "server-otpneurev");
        let file = s.dir.join("team.rdpdb");
        let rev = || std::fs::read_to_string(s.dir.join("team.rev")).unwrap();
        assert_eq!(rev(), "r1");
        assert_eq!(clear_server_otp(&file, &["niemand".to_string()]).unwrap(), 0);
        assert_eq!(rev(), "r1", "nichts geändert, Revision bleibt");
        assert_eq!(clear_server_otp(&file, &[]).unwrap(), 1);
        let new = rev();
        assert!(new != "r1" && valid_revision(&new), "{new}");
        assert_eq!(clear_server_otp(&file, &[]).unwrap(), 0);
        assert_eq!(rev(), new);
        // Was der Client sieht: die neue Revision
        s.state.lock().unwrap().db_cache.clear();
        let (code, v) = admin_session(&s, serde_json::json!({}));
        assert_eq!(code, 200, "{v}");
        let bearer = format!("Bearer {}", v["token"].as_str().unwrap());
        assert_eq!(json(&call(s.addr, "GET", "/api/db/team/revision", &[("Authorization", bearer.as_str())], b"").2)["revision"], new.as_str());
    }

    /// Der Server meldet die Release-Nummer, also die erste version-Zeile der obersten
    /// Cargo.toml, die auch make-release.ps1 liest.
    #[test]
    fn reports_release_version() {
        let root = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../Cargo.toml"));
        let release = root.lines().find_map(|l| l.strip_prefix("version = \"")).and_then(|v| v.strip_suffix('"')).expect("version in Cargo.toml");
        let s = start_test("version");
        let health = get(s.addr, "/api/health");
        assert!(health.contains(&format!("\"version\":\"{release}\"")), "{health}");
        let info = get(s.addr, "/info");
        assert!(info.contains(&format!("(Version {release})")), "Startseite ohne {release}");
    }

    #[test]
    fn query_decoding_and_csp() {
        assert_eq!(query("/x?user=J%C3%BCrgen%20%26%20Co%2B&a=b+c")["user"], "Jürgen & Co+");
        assert_eq!(query("/x?a=b+c")["a"], "b+c");
        assert_eq!(url_decode("%zz%4"), "%zz%4");
        // JSON-Antworten und Startseite: nichts nachladen, nirgends einbetten
        let s = start_test("csp");
        let health = get(s.addr, "/api/health");
        assert!(health.contains("Content-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\n"), "{health}");
        assert!(health.contains("X-Content-Type-Options: nosniff\r\n") && health.contains("Cache-Control: no-store\r\n"), "{health}");
        let info = get(s.addr, "/");
        assert!(info.starts_with("HTTP/1.1 200") && info.contains("Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'"), "{info}");
        // Kein Webinterface: andere Dateien gibt es nicht
        assert!(get(s.addr, "/index.html").starts_with("HTTP/1.1 404"));
    }

    /// Ein Client, der seine Anfrage oder seinen Body nie zu Ende schickt, darf die anderen
    /// nicht aufhalten.
    #[test]
    fn slow_client_does_not_block_others() {
        let s = start_test("slowloris");
        // Schickt den Kopf nie zu Ende
        let mut stuck = TcpStream::connect(s.addr).unwrap();
        write!(stuck, "GET /api/health HTTP/1.1\r\nHost: x\r\n").unwrap();
        // Schickt seinen Body nie zu Ende
        let mut slow = TcpStream::connect(s.addr).unwrap();
        write!(slow, "PUT /api/db/team/create HTTP/1.1\r\nHost: x\r\nX-Init-Token: x\r\nContent-Length: 10000\r\n\r\nabc").unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let t = Instant::now();
        let resp = get(s.addr, "/api/db/team/exists");
        assert!(resp.contains("\"exists\""), "keine Antwort: {resp:?}");
        assert!(t.elapsed() < Duration::from_secs(3));
        drop((stuck, slow));
    }

    /// Wer tröpfchenweise sendet, hält die Sperre nicht; ein normaler Upload kommt durch.
    #[test]
    fn slow_upload_is_cut_off() {
        struct Drip(usize, Duration);
        impl std::io::Read for Drip {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                if self.0 == 0 {
                    return Ok(0);
                }
                std::thread::sleep(self.1);
                self.0 -= 1;
                b[0] = 1;
                Ok(1)
            }
        }
        let pace = Pace { grace: Duration::from_millis(50), rate: 10_000, max: Duration::from_secs(60) };
        let up = || Upload { start: Instant::now(), bytes: AtomicU64::new(0) };
        let t0 = Instant::now();
        assert_eq!(read_body(&mut Drip(1000, Duration::from_millis(10)), 5000, Some((&up(), &pace))).unwrap_err(), too_slow_text());
        assert!(t0.elapsed() < Duration::from_secs(5));
        let short = Pace { grace: Duration::from_secs(60), rate: 1, max: Duration::from_millis(50) };
        assert_eq!(read_body(&mut Drip(1000, Duration::from_millis(10)), 5000, Some((&up(), &short))).unwrap_err(), too_slow_text());
        // Der Gut-Fall mit den echten Grenzen: 50 ms sind auf einem ausgelasteten Rechner schnell vorbei
        let mut done = up();
        assert_eq!(read_body(&mut Drip(20, Duration::ZERO), 5000, Some((&done, &UPLOAD_PACE))).unwrap().len(), 20);
        done.start -= Duration::from_secs(120);
        assert!(!done.too_slow(&pace), "alles da: danach zählt die Zeit nicht mehr");
        assert_eq!(read_body(&mut Drip(20, Duration::ZERO), 10, None).unwrap_err(), "Datei zu groß.");
    }

    /// Datenbank `team` am Server (Revision r1) und eine Anmeldung des Admins (Kopfzeile).
    fn team_and_login(s: &TestServer, name: &str) -> (crate::verify::tests::TmpDb, String) {
        let db = team(name);
        assert_eq!(call(s.addr, "PUT", "/api/db/team/create", &[("X-Init-Token", "x"), ("X-Revision", "r1")], &std::fs::read(&*db).unwrap()).0, 200);
        let (code, v) = admin_session(s, serde_json::json!({}));
        assert_eq!(code, 200, "{v}");
        (db, format!("Bearer {}", v["token"].as_str().unwrap()))
    }

    /// Letzte Anmeldung je Konto: beim Anmelden festgehalten, ohne neue Fassung der Datenbank, auch
    /// nach einem Neustart noch da, abrufbar nur für Administratoren.
    #[test]
    fn last_logins_for_admins_only() {
        let s = start_test("logins");
        let before = unix_now();
        let (_db, bearer) = team_and_login(&s, "server-logins");
        let get = |auth: &[(&str, &str)]| call(s.addr, "GET", "/api/db/team/logins", auth, b"");
        assert_eq!(get(&[]).0, 401);
        let auth = [("Authorization", bearer.as_str())];
        let (code, _, body) = get(&auth);
        let at = json(&body)["logins"][ADMIN].as_u64().unwrap();
        assert!(code == 200 && (before..=unix_now()).contains(&at), "{at}");
        assert_eq!(json(&call(s.addr, "GET", "/api/db/team/revision", &auth, b"").2)["revision"], "r1", "keine neue Fassung");
        // Entfernte Konten fallen weg, eine beschädigte Datei hält keine Anmeldung auf
        let mut l = files::logins(&s.dir, "team");
        l.insert("weg".into(), 1);
        files::save_logins(&s.dir, "team", &l).unwrap();
        assert_eq!(admin_session(&s, serde_json::json!({})).0, 200);
        assert_eq!(files::logins(&s.dir, "team").keys().collect::<Vec<_>>(), [ADMIN]);
        std::fs::write(s.dir.join("team.logins.json"), "kaputt").unwrap();
        assert_eq!(admin_session(&s, serde_json::json!({})).0, 200);
        assert_eq!(files::logins(&s.dir, "team").len(), 1);
        rusqlite::Connection::open(s.dir.join("team.rdpdb")).unwrap().execute("UPDATE users SET role = 'reader'", []).unwrap();
        s.state.lock().unwrap().db_cache.clear();
        assert_eq!(get(&auth).0, 403);
    }

    /// Frühere Fassungen: Liste und Datei nur für Administratoren, nie etwas außerhalb des Ordners.
    #[test]
    fn versions_for_admins_only() {
        let s = start_test("fassungen");
        let (_db, bearer) = team_and_login(&s, "server-fassungen");
        let auth = [("Authorization", bearer.as_str())];
        let get = |path: &str, auth: &[(&str, &str)]| call(s.addr, "GET", &format!("/api/db/team/versions{path}"), auth, b"");
        assert_eq!(json(&get("", &auth).2)["versions"].as_array().unwrap().len(), 0, "noch keine");
        let dir = s.dir.join("versions").join("team");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("20261220-101500000Z.rdpdb"), b"alt").unwrap();
        std::fs::write(dir.join("20261221-101500000Z.rdpdb"), b"neuer").unwrap();
        std::fs::write(dir.join("geheim.txt"), b"nein").unwrap();
        let v = json(&get("", &auth).2);
        let ids: Vec<&str> = v["versions"].as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["20261221-101500000Z", "20261220-101500000Z"]);
        assert_eq!((v["versions"][1]["at"].as_i64(), v["versions"][1]["size"].as_u64()), (Some(1_797_761_700), Some(3)));
        let (code, _, body) = get("/20261220-101500000Z", &auth);
        assert_eq!((code, body.as_slice()), (200, b"alt".as_slice()));
        for bad in ["/geheim", "/..%2F..%2Fteam", "/..", "/20261220-101500000Z.rdpdb"] {
            assert_eq!(get(bad, &auth).0, 410, "{bad}");
        }
        assert_eq!(get("", &[]).0, 401);
        assert_eq!(get("/20261220-101500000Z", &[]).0, 401);
        rusqlite::Connection::open(s.dir.join("team.rdpdb")).unwrap().execute("UPDATE users SET role = 'editor'", []).unwrap();
        s.state.lock().unwrap().db_cache.clear();
        assert_eq!((get("", &auth).0, get("/20261220-101500000Z", &auth).0), (403, 403));
    }

    /// Programmdateien nur für angemeldete Konten (jede Rolle), nur vollständig und nur unter ihren Namen.
    #[test]
    fn client_files_need_a_login() {
        let s = start_test("programm");
        let (_db, bearer) = team_and_login(&s, "server-programm");
        let auth = [("Authorization", bearer.as_str())];
        let get = |path: &str, auth: &[(&str, &str)]| call(s.addr, "GET", &format!("/api/db/team/client{path}"), auth, b"");
        assert!(json(&get("", &auth).2)["update"].is_null(), "noch keine");
        let dir = s.dir.join("client");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("update.json"), br#"{"version":"9.1.1","size":3,"msi_size":4,"sig":"x"}"#).unwrap();
        std::fs::write(dir.join(client::EXE), b"exe").unwrap();
        assert!(json(&get("", &auth).2)["update"].is_null(), "MSI fehlt");
        std::fs::write(dir.join(client::MSI), b"halb und zu lang").unwrap();
        assert!(json(&get("", &auth).2)["update"].is_null(), "andere Größe");
        std::fs::write(dir.join(client::MSI), b"msi.").unwrap();
        rusqlite::Connection::open(s.dir.join("team.rdpdb")).unwrap().execute("UPDATE users SET role = 'reader'", []).unwrap();
        s.state.lock().unwrap().db_cache.clear();
        let v = json(&get("", &auth).2);
        assert!(v["update"]["version"] == "9.1.1" && v["update"]["sig"] == "x", "{v}");
        assert_eq!((get("/Remoteject.exe", &auth).2, get("/Remoteject-system.msi", &auth).2), (b"exe".to_vec(), b"msi.".to_vec()));
        for bad in ["/update.json", "/..", "/..%2Fserver-secret.bin", "/remoteject.exe.bak"] {
            assert_eq!(get(bad, &auth).0, 410, "{bad}");
        }
        for path in ["", "/Remoteject.exe", "/Remoteject-system.msi"] {
            assert_eq!(get(path, &[]).0, 401, "{path}");
        }
    }

    /// Ein Upload, von dem gar nichts mehr kommt, hält die Sperre nicht ewig: `read_body` hängt dann
    /// im Lesen und merkt es selbst nicht.
    #[test]
    fn silent_upload_loses_lock() {
        let s = start_test("schweigt");
        let (_db, bearer) = team_and_login(&s, "server-schweigt");
        let auth = [("Authorization", bearer.as_str())];
        let lock = || call(s.addr, "POST", "/api/db/team/lock", &auth, b"");
        assert_eq!(lock().0, 200);
        let upload = |secs: u64, bytes: u64| {
            let past = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
            let start = Instant::now().checked_sub(Duration::from_secs(secs)).unwrap();
            let mut st = s.state.lock().unwrap();
            let l = st.locks.get_mut("team").expect("Sperre");
            (l.expires, l.uploading) = (past, Some(Arc::new(Upload { start, bytes: AtomicU64::new(bytes) })));
        };
        upload(200, 100 << 20);
        assert_eq!(lock().0, 200, "kommt voran: Sperre bleibt");
        upload(40, 1000);
        let (code, _, body) = lock();
        assert_eq!((code, json(&body)["barred"].as_bool()), (423, Some(true)));
        assert!(s.state.lock().unwrap().locks.is_empty());
    }

    /// Geänderter Inhalt braucht eine neue Revision, sonst merken die anderen PCs nichts davon.
    /// Derselbe Inhalt darf jede haben.
    #[test]
    fn changed_content_needs_new_revision() {
        let s = start_test("gleicherev");
        let (db, bearer) = team_and_login(&s, "server-gleicherev");
        let auth = ("Authorization", bearer.as_str());
        assert_eq!(call(s.addr, "POST", "/api/db/team/lock", &[auth], b"").0, 200);
        let changed = edit(&db, "server-gleicherev-n", |c| {
            c.execute("UPDATE connections SET data = x'02' WHERE id = 'c1'", []).unwrap();
            audit(c, ADMIN, "admin", &admin_key(), "c1");
        });
        let upload = |file: &Path, base: &str, rev: &str| call(s.addr, "PUT", "/api/db/team/file", &[auth, ("X-Base-Revision", base), ("X-Revision", rev)], &std::fs::read(file).unwrap()).0;
        let stored = || std::fs::read(s.dir.join("team.rdpdb")).unwrap();
        assert_eq!(upload(&changed, "r1", "r1"), 400);
        assert_eq!(stored(), std::fs::read(&*db).unwrap(), "abgelehnt: Inhalt bleibt");
        assert_eq!(upload(&db, "r1", "r1"), 200, "gleicher Inhalt, gleiche Revision");
        assert_eq!(upload(&db, "r1", "r2"), 200, "gleicher Inhalt, die Revision folgt dem Client");
        assert_eq!(upload(&changed, "r2", "r3"), 200);
        assert_eq!(stored(), std::fs::read(&*changed).unwrap());
        assert!(!s.dir.join("team.upload").exists());
    }

    /// Anhalten (Dienststopp, SIGTERM) lässt einen begonnenen Upload samt Antwort fertig werden.
    #[test]
    fn stop_finishes_running_upload() {
        let mut s = start_test("anhalten");
        let bytes = std::fs::read(&*team("server-anhalten")).unwrap();
        let mut c = TcpStream::connect(s.addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write!(c, "PUT /api/db/team/create HTTP/1.1\r\nHost: x\r\nX-Init-Token: x\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", bytes.len()).unwrap();
        let (first, rest) = bytes.split_at(bytes.len() / 2);
        c.write_all(first).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let h = s.h.take().unwrap();
        h.stopper().stop();
        let waiting = std::thread::spawn(move || h.wait());
        std::thread::sleep(Duration::from_millis(500));
        assert!(!waiting.is_finished(), "Upload läuft noch");
        c.write_all(rest).unwrap();
        let mut out = String::new();
        let _ = c.read_to_string(&mut out);
        assert!(out.starts_with("HTTP/1.1 200"), "{out:?}");
        assert!(waiting.join().unwrap());
        assert_eq!(std::fs::read(s.dir.join("team.rdpdb")).unwrap(), bytes);
    }

    /// Viele Benutzer hinter einer Adresse haben Platz, eine Adresse allein belegt nie alles.
    #[test]
    fn one_address_never_takes_all() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        for set in ["", "300", "1000"] {
            let limits = Limits::new(&Config::from_vars(|k| (k == "REMOTEJECT_PER_IP").then(|| set.to_string())));
            let counts = Arc::new(Mutex::new(HashMap::new()));
            let mut slots = vec![];
            while let Some(s) = Slot::take(&counts, ip("10.0.0.5"), limits) {
                slots.push(s);
            }
            assert_eq!(slots.len(), if set.is_empty() { DEFAULT_PER_IP } else { set.parse().unwrap() });
            assert!(Slot::take(&counts, ip("10.0.0.6"), limits).is_some(), "{set}: andere Adresse kommt noch durch");
            slots.clear();
            assert!(counts.lock().unwrap().is_empty());
        }
    }

    /// Dieselbe Adresse in verschiedenen Schreibweisen zählt als eine, IPv4 über einen
    /// IPv6-Socket nicht als gemeinsames /64-Netz aller Clients.
    #[test]
    fn address_spellings() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        for (text, want) in [("10.0.0.5", "10.0.0.5"), (" 10.0.0.5:51234 ", "10.0.0.5"), ("::ffff:10.0.0.5", "10.0.0.5"), ("[2001:db8::1]:443", "2001:db8::1"), ("[2001:db8::1]", "2001:db8::1")] {
            assert_eq!(forwarded_ip(text), Some(ip(want)), "{text}");
        }
        assert_eq!(forwarded_ip("unknown"), None);
        assert_eq!(tls::slot_ip(ip("::ffff:10.0.0.5")), ip("10.0.0.5"));
        assert_eq!(tls::slot_ip(ip("2001:db8::1:2:3:4")), ip("2001:db8::"));
    }

    /// Werte, die nicht zählen, stehen beim Start im Log.
    #[test]
    fn notes_name_unusable_values() {
        assert!(Config::notes(|_| None).is_empty());
        let good = |k: &str| [("REMOTEJECT_TLS", "OFF"), ("REMOTEJECT_KEEP", "0"), ("REMOTEJECT_PER_IP", " 200 "), ("REMOTEJECT_MAX_UPLOAD_MB", "512"), ("REMOTEJECT_INIT_TOKEN", "0123456789abcdef"), ("REMOTEJECT_TRUSTED_PROXY", "10.0.0.5, 172.16.0.0/12,")].iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        assert!(Config::notes(good).is_empty(), "{:?}", Config::notes(good));
        assert_eq!((Config::from_vars(good).keep_versions, Config::from_vars(good).per_ip), (0, 200));
        let bad = |k: &str| [("REMOTEJECT_TLS", "aus"), ("REMOTEJECT_KEEP", "viele"), ("REMOTEJECT_PER_IP", "0"), ("REMOTEJECT_MAX_UPLOAD_MB", "0"), ("REMOTEJECT_INIT_TOKEN", "geheimü"), ("REMOTEJECT_TRUSTED_PROXY", "proxy, 10.0.0.5")].iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        assert_eq!(Config::notes(bad).len(), 7, "{:?}", Config::notes(bad));
        assert_eq!(Config::from_vars(bad).per_ip, DEFAULT_PER_IP);
    }

    /// Lässt sich der Einrichtungscode nicht ablegen, startet der Server nicht mit einem, den
    /// niemand nachlesen kann.
    #[test]
    fn setup_code_must_be_stored() {
        let dir = std::env::temp_dir().join(format!("remoteject-server-test-code-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join(edition::SETUP_FILE);
        assert!(stored_token(&file).is_err(), "Ordner fehlt");
        std::fs::create_dir_all(&dir).unwrap();
        let t = stored_token(&file).unwrap();
        assert_eq!((t.len(), stored_token(&file).unwrap()), (24, t.clone()), "bleibt beim nächsten Start");
        std::fs::write(&file, "\u{feff}geheim\r\n").unwrap();
        assert_eq!(stored_token(&file).unwrap(), "geheim");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ohne Anmeldung nimmt der Server keine großen Bodies in den Speicher.
    #[test]
    fn large_body_needs_session() {
        let s = start_test("bigbody");
        let mut c = TcpStream::connect(s.addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let body = vec![b'a'; 200 * 1024];
        write!(c, "PUT /api/db/team/file HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
        let _ = c.write_all(&body);
        let mut out = String::new();
        let _ = c.read_to_string(&mut out);
        assert!(["401", "404", "413"].iter().any(|code| out.starts_with(&format!("HTTP/1.1 {code}"))), "{out:?}");
    }

    /// Format der Vorversions-Namen und der Log-Zeitstempel (alte Dateien sortieren weiter richtig).
    #[test]
    fn stamps_keep_their_format() {
        let v = version_stamp();
        let b = v.as_bytes();
        assert_eq!(v.len(), 19, "{v}");
        assert!(b[..8].iter().chain(&b[9..18]).all(|c| c.is_ascii_digit()) && b[8] == b'-' && b[18] == b'Z', "{v}");
        let l = log_stamp();
        let b = l.as_bytes();
        assert!(l.len() == 19 && b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && b[13] == b':' && b[16] == b':', "{l}");
    }

    /// Eine riesige angekündigte Länge ohne Body darf den Server nicht beenden: Der Rest wird
    /// beim Verwerfen in kleinen Stücken gelesen, nicht in einem Puffer dieser Größe.
    #[test]
    fn huge_content_length_keeps_server_alive() {
        let s = start_test("hugelength");
        let mut c = TcpStream::connect(s.addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(c, "GET /api/health HTTP/1.1\r\nHost: x\r\nContent-Length: 4611686018427387904\r\n\r\n").unwrap();
        c.shutdown(std::net::Shutdown::Write).unwrap();
        let mut out = String::new();
        let _ = c.read_to_string(&mut out);
        std::thread::sleep(Duration::from_millis(300));
        assert!(get(s.addr, "/api/health").starts_with("HTTP/1.1 200"), "Server antwortet nicht mehr");
    }

    /// Ein chunked Body, den der Server nicht ganz liest, darf nicht als nächste Anfrage auf
    /// derselben Verbindung ausgewertet werden.
    #[test]
    fn chunked_body_rest_is_no_second_request() {
        let s = start_test("chunked");
        let mut c = TcpStream::connect(s.addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let smuggled = "GET /api/db/nosuch/exists HTTP/1.1\r\nHost: x\r\n\r\n";
        let data = format!("{}{smuggled}", "a".repeat(16385));
        write!(c, "POST /api/health HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{data}\r\n0\r\n\r\n", data.len()).unwrap();
        let mut out = String::new();
        let _ = c.read_to_string(&mut out);
        assert_eq!(out.matches("HTTP/1.1 ").count(), 1, "{out:?}");
        assert!(out.starts_with("HTTP/1.1 411") && !out.contains("\"exists\""), "{out:?}");
    }

    /// Der Kopf einer Anfrage ist begrenzt, und wie lang ihr Body ist, muss eindeutig sein.
    #[test]
    fn request_head_is_limited() {
        let s = start_test("kopf");
        let ask = |lines: &str| raw(s.addr, format!("GET /api/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{lines}\r\n").as_bytes());
        let many = |n: usize| (0..n).map(|i| format!("X-{i}: 1\r\n")).collect::<String>();
        assert!(ask(&many(90)).starts_with("HTTP/1.1 200"));
        assert!(ask(&many(101)).starts_with("HTTP/1.1 431"));
        assert!(ask(&format!("X: {}\r\n", "a".repeat(15_000))).starts_with("HTTP/1.1 200"));
        // Genau bis zur Grenze: läge noch Ungelesenes bereit, käme statt der Antwort ein Abbruch
        let start = "GET / HTTP/1.1\r\nX: ";
        assert!(raw(s.addr, format!("{start}{}", "a".repeat(16 * 1024 + 1 - start.len())).as_bytes()).starts_with("HTTP/1.1 431"));
        for bad in ["Content-Length: +5\r\n", "Content-Length: 5x\r\n", "Content-Length:\r\n", "Content-Length: 0\r\nContent-Length: 0\r\n", "Content-Length: 99999999999999999999999\r\n"] {
            let out = ask(bad);
            assert!(out.starts_with("HTTP/1.1 400"), "{bad:?}: {out:?}");
        }
        assert!(ask("Transfer-Encoding: identity\r\n").starts_with("HTTP/1.1 411"));
        assert!(ask("Content-Length: 0\r\n").starts_with("HTTP/1.1 200"));
    }

    /// HTTP/2.0 im Klartext: Antwort, Ende, und die Verbindung zählt nicht weiter. Vorher blieb jedes Mal ein
    /// Thread hängen; hier wären nach acht solchen alle Plätze weg.
    #[test]
    fn newer_http_version_leaves_nothing_behind() {
        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        srv.limit_connections(8);
        let addr = srv.server_addr().to_ip().unwrap();
        for i in 0..40 {
            let out = raw(addr, b"GET / HTTP/2.0\r\n\r\n");
            assert!(out.starts_with("HTTP/1.1 505"), "{i}: {out:?}");
        }
        // Und offene Verbindungen sind wirklich begrenzt, auch ohne eine Anfrage
        let _open: Vec<TcpStream> = (0..8).map(|_| TcpStream::connect(addr).unwrap()).collect();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(raw(addr, b""), "");
    }

    /// Kopf und kleiner Body haben zusammen eine Frist, auch wenn immer wieder etwas ankommt. Für große
    /// Bodys gilt nur, dass überhaupt etwas kommt.
    #[test]
    fn dripped_request_ends() {
        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        srv.limit_request_time(Duration::from_millis(1500));
        let addr = srv.server_addr().to_ip().unwrap();
        let drip = |head: &str, n: usize| {
            let mut c = TcpStream::connect(addr).unwrap();
            c.write_all(head.as_bytes()).unwrap();
            for i in 0..n {
                std::thread::sleep(Duration::from_millis(20));
                if c.write_all(b"a").is_err() {
                    return i;
                }
            }
            n
        };
        assert!(drip("GET / HTTP/1.1\r\nX: ", 1500) < 1500, "Kopf");
        assert!(drip("POST / HTTP/1.1\r\nContent-Length: 1000\r\n\r\n", 999) < 999, "kleiner Body");
        // Großer Body: 100 mal 20 ms sind mehr als die 1,5 s
        let ask = std::thread::spawn(move || {
            let mut c = TcpStream::connect(addr).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            write!(c, "POST / HTTP/1.1\r\nConnection: close\r\nContent-Length: 10000\r\n\r\n").unwrap();
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(20));
                c.write_all(&[b'a'; 100]).unwrap();
            }
            let mut out = String::new();
            let _ = c.read_to_string(&mut out);
            out
        });
        let mut req = srv.recv_timeout(Duration::from_secs(20)).unwrap().expect("keine Anfrage");
        req.read_stall(Duration::from_secs(20));
        let mut body = vec![];
        req.as_reader().read_to_end(&mut body).unwrap();
        assert_eq!(body.len(), 10000);
        req.respond(Response::from_string("da")).unwrap();
        assert!(ask.join().unwrap().ends_with("da"));
    }

    fn create(s: &TestServer, name: &str, headers: &[(&str, &str)], body: &[u8]) -> (u16, String) {
        let (code, _, b) = call(s.addr, "PUT", &format!("/api/db/{name}/create"), headers, body);
        (code, json(&b)["id"].as_str().unwrap_or("").to_string())
    }

    /// Nur die genaue Schreibweise ist die Datenbank. Sonst hätte jede andere unter Windows ihre eigene Sperre
    /// und ihre eigenen OTP-Versuche.
    #[test]
    fn name_counts_as_spelled() {
        let s = start_test("schreibweise");
        let db = team_with_otp(&s, "server-schreibweise");
        let bytes = std::fs::read(&*db).unwrap();
        for name in ["Team", "TEAM", "tEam"] {
            assert_eq!(json(&call(s.addr, "GET", &format!("/api/db/{name}/exists"), &[], b"").2)["exists"], false, "{name}");
            for (method, action) in [("GET", "challenge?user_id=x"), ("POST", "session"), ("POST", "lock"), ("GET", "file")] {
                let (code, _, b) = call(s.addr, method, &format!("/api/db/{name}/{action}"), &[], b"{}");
                assert_eq!((code, json(&b)["id"].as_str()), (404, Some("no_db")), "{name}/{action}");
            }
            // Anlegen und Überschreiben unter einer anderen Schreibweise auch nicht
            for h in [&[("X-Init-Token", "x")][..], &[("X-Init-Token", "x"), ("X-Overwrite", "1")]] {
                assert_eq!(create(&s, name, h, &bytes), (409, "db_exists".into()), "{name}");
            }
        }
        assert_eq!(json(&call(s.addr, "GET", "/api/db/team/exists", &[], b"").2)["exists"], true);
        assert_eq!(files::find(&s.dir, "team"), files::Found::Yes);
        assert_eq!((files::find(&s.dir, "TEAM"), files::find(&s.dir, "tea")), (files::Found::OtherCase, files::Found::No));
    }

    /// Die Bremse für den Einrichtungscode greift vor dem Vergleich: danach sieht auch der richtige Code
    /// aus wie ein falscher. Hinter einem Proxy zählt die Adresse, die er selbst angehängt hat.
    #[test]
    fn setup_code_is_braked_before_it_is_compared() {
        let s = start_test("bremse");
        s.state.lock().unwrap().trusted = trusted_proxies(&["127.0.0.1".into()]);
        for i in 0..LOGIN_PER_MINUTE {
            let own = format!("10.9.8.{i}");
            assert_eq!(create(&s, "neu", &[("X-Init-Token", "falsch"), ("X-Forwarded-For", &own), ("X-Forwarded-For", "192.0.2.9")], b"").0, 403, "{i}");
        }
        let big = vec![0u8; 100_000];
        for token in ["falsch", "x"] {
            for body in [&b""[..], &big] {
                let got = create(&s, "neu", &[("X-Init-Token", token), ("X-Forwarded-For", "10.9.9.9"), ("X-Forwarded-For", "192.0.2.9")], body);
                assert_eq!(got, (429, "too_many_tries".into()), "{token}, {}", body.len());
            }
        }
        assert_eq!(create(&s, "neu", &[("X-Init-Token", "falsch"), ("X-Forwarded-For", "192.0.2.10")], b"").0, 403, "andere Adresse");
        // IPv6: ein Anschluss hat ein ganzes /64, das zählt als eine Adresse
        let mut st = s.state.lock().unwrap();
        let ip = |i: u32| format!("2001:db8::{i:x}").parse::<std::net::IpAddr>().unwrap();
        assert!((0..LOGIN_PER_MINUTE).all(|i| st.allow_login(ip(i), "v6").ok));
        assert!(!st.allow_login(ip(9999), "v6").ok);
    }

    /// Unter einer Sperre läuft ein Upload, jeder weitere bekommt 409: jeder liegt ganz im Speicher.
    #[test]
    fn one_upload_at_a_time() {
        let s = start_test("einupload");
        let (db, bearer) = team_and_login(&s, "server-einupload");
        let auth = ("Authorization", bearer.as_str());
        assert_eq!(call(s.addr, "POST", "/api/db/team/lock", &[auth], b"").0, 200);
        let put = || {
            let (code, _, b) = call(s.addr, "PUT", "/api/db/team/file", &[auth, ("X-Base-Revision", "r1"), ("X-Revision", "r2")], &std::fs::read(&*db).unwrap());
            (code, json(&b)["id"].as_str().unwrap_or("").to_string())
        };
        let running = Arc::new(Upload { start: Instant::now(), bytes: AtomicU64::new(0) });
        s.state.lock().unwrap().locks.get_mut("team").unwrap().uploading = Some(running.clone());
        assert_eq!(put(), (409, "upload_running".into()));
        let mut st = s.state.lock().unwrap();
        let l = st.locks.get_mut("team").unwrap();
        assert!(l.uploading.as_ref().is_some_and(|u| Arc::ptr_eq(u, &running)), "der laufende bleibt eingetragen");
        l.uploading = None;
        drop(st);
        assert_eq!(put().0, 200);
    }

    /// `REMOTEJECT_MAX_UPLOAD_MB` begrenzt neue Datenbanken, eine vorhandene darf weiter wachsen.
    #[test]
    fn upload_size_is_limited() {
        assert_eq!(Config::max_upload(|_| None), 128 << 20);
        let set = |v: &'static str| Config::max_upload(move |k| (k == "REMOTEJECT_MAX_UPLOAD_MB").then(|| v.to_string()));
        assert_eq!((set(" 300 "), set("0"), set("9999"), set("viel")), (300 << 20, 128 << 20, 128 << 20, 128 << 20));

        let s = start_test("obergrenze");
        s.state.lock().unwrap().max_upload = 50 * 1024;
        let db = team("server-obergrenze");
        let bytes = std::fs::read(&*db).unwrap();
        assert!(bytes.len() > 50 * 1024);
        assert_eq!(create(&s, "team", &[("X-Init-Token", "x")], &bytes), (413, "too_large".into()));
        // Schon da und größer als die Einstellung: bis zum Doppelten
        std::fs::write(s.dir.join("team.rdpdb"), &bytes).unwrap();
        let st = s.state.lock().unwrap();
        assert_eq!((st.upload_limit("team"), st.upload_limit("neu")), (bytes.len() as u64 * 2, 50 * 1024));
        drop(st);
        assert_eq!(create(&s, "team", &[("X-Init-Token", "x"), ("X-Overwrite", "1")], &bytes).0, 200);
    }

    /// Eine frühere Revision kommt nicht wieder, auch nicht nach einem Neustart: wer sie noch kennt,
    /// hielte den neuen Stand für seinen eigenen.
    #[test]
    fn earlier_revision_is_not_reused() {
        let s = start_test("altrev");
        let (db, bearer) = team_and_login(&s, "server-altrev");
        let auth = ("Authorization", bearer.as_str());
        assert_eq!(call(s.addr, "POST", "/api/db/team/lock", &[auth], b"").0, 200);
        let version = |n: u8| {
            edit(&db, &format!("server-altrev-{n}"), |c| {
                c.execute("UPDATE connections SET data = ?1 WHERE id = 'c1'", [vec![n]]).unwrap();
                audit(c, ADMIN, "admin", &admin_key(), "c1");
            })
        };
        let put = |file: &Path, base: &str, rev: &str| {
            let (code, _, b) = call(s.addr, "PUT", "/api/db/team/file", &[auth, ("X-Base-Revision", base), ("X-Revision", rev)], &std::fs::read(file).unwrap());
            (code, json(&b)["id"].as_str().unwrap_or("").to_string())
        };
        let two = version(2);
        assert_eq!(put(&two, "r1", "r2").0, 200);
        let three = edit(&two, "server-altrev-3", |c| {
            c.execute("UPDATE connections SET data = x'03' WHERE id = 'c1'", []).unwrap();
            audit(c, ADMIN, "admin", &admin_key(), "c1");
        });
        assert_eq!(put(&three, "r2", "r1"), (400, "same_revision".into()), "neuer Inhalt");
        assert_eq!(put(&two, "r2", "r1"), (400, "same_revision".into()), "gleicher Inhalt");
        assert_eq!(put(&two, "r2", "r2").0, 200, "dieselbe noch einmal, etwa nach einer verlorenen Antwort");
        assert_eq!(create(&s, "team", &[("X-Init-Token", "x"), ("X-Overwrite", "1"), ("X-Revision", "r1")], &std::fs::read(&*db).unwrap()), (400, "same_revision".into()));
        assert_eq!(put(&three, "r2", "r3").0, 200);
        // Steht neben der Datenbank, gilt also auch nach einem Neustart
        assert_eq!(files::past_revisions(&s.dir, "team"), ["r1", "r2"]);
        let long: Vec<String> = (0..700).map(|i| i.to_string()).collect();
        files::save_past_revisions(&s.dir, "lang", &long).unwrap();
        assert_eq!(files::past_revisions(&s.dir, "lang"), long[200..]);
    }

    /// Wer kein Konto hat, füllt das Log nicht: danach steht dort nur noch, wie viele es waren.
    #[test]
    fn log_lines_without_account_are_limited() {
        let s = start_test("laut");
        let mut st = s.state.lock().unwrap();
        for i in 0..500 {
            st.log_noise(&format!("lärm {i}"));
        }
        let log = || std::fs::read_to_string(s.dir.join("server.log")).unwrap();
        assert_eq!(log().matches("lärm").count(), NOISE_PER_MINUTE as usize);
        st.noise.0 = Instant::now().checked_sub(Duration::from_secs(61)).unwrap();
        st.log_noise("lärm danach");
        assert!(log().contains(&format!("{} weitere", 500 - NOISE_PER_MINUTE)) && log().contains("lärm danach"), "{}", log());
    }

    /// Unbekannte Konten: gleiche Antwort wie bei falscher Signatur, und geprüft wird gegen einen
    /// echten Schlüssel (einen ungültigen wiese die Prüfung sofort ab, das wäre messbar schneller).
    #[test]
    fn unknown_account_looks_like_wrong_signature() {
        assert!(ed25519_dalek::VerifyingKey::from_bytes(no_account_key().try_into().unwrap()).is_ok());
        let s = start_test("unbekannt");
        let _db = team_and_login(&s, "server-unbekannt");
        let answer = |uid: &str| {
            let v = json(&call(s.addr, "GET", &format!("/api/db/team/challenge?user_id={uid}"), &[], b"").2);
            let body = serde_json::json!({ "user_id": uid, "nonce": v["nonce"], "sig": hex(&[1; 64]) });
            let (code, _, b) = call(s.addr, "POST", "/api/db/team/session", &[], body.to_string().as_bytes());
            (code, json(&b))
        };
        let known = answer(ADMIN);
        assert_eq!((known.0, known.1["id"].as_str()), (401, Some("bad_login")));
        assert_eq!(answer("c1111111-1111-4111-8111-111111111111"), known);
    }

    /// Standardwerte der Umgebungsvariablen, leere Werte zählen als nicht gesetzt.
    #[test]
    fn default_port_is_8444() {
        assert_eq!(DEFAULT_LISTEN, "0.0.0.0:8444");
        let c = Config::from_vars(|_| None);
        assert_eq!(c.listen, "0.0.0.0:8444");
        assert_eq!(c.data_dir, PathBuf::from("data"));
        assert!(matches!(c.tls, Tls::Auto));
        assert_eq!(c.hostname, "remoteject");
        assert_eq!((c.keep_versions, c.per_ip), (50, 100));
        assert!(c.trusted_proxy.is_empty());
        let c = Config::from_vars(|k| {
            Some(match k {
                "REMOTEJECT_LISTEN" => " ",
                "REMOTEJECT_TLS" => "files",
                "REMOTEJECT_KEEP" => "viele",
                "REMOTEJECT_TRUSTED_PROXY" => " 10.0.0.5, 172.16.0.0/12 ,",
                _ => return None,
            }
            .to_string())
        });
        assert_eq!(c.listen, "0.0.0.0:8444");
        assert!(matches!(&c.tls, Tls::Files { cert, key } if cert == &PathBuf::from("cert.pem") && key == &PathBuf::from("key.pem")));
        assert_eq!(c.keep_versions, 50, "unlesbare Zahl: Standard");
        assert_eq!(c.trusted_proxy, ["10.0.0.5", "172.16.0.0/12"]);
        let c = Config::from_vars(|k| (k == "REMOTEJECT_TLS").then(|| "OFF".to_string()));
        assert!(matches!(c.tls, Tls::Off));
    }

    /// Ohne Einrichtungscode startet der Server nicht (ein leerer Code passte zu einem leeren Kopf).
    #[test]
    fn empty_init_token_refuses_start() {
        let dir = std::env::temp_dir().join(format!("remoteject-server-test-notoken-{}", std::process::id()));
        let cfg = Config { init_token: " ".into(), data_dir: dir.clone(), listen: "127.0.0.1:0".into(), ..Config::from_vars(|_| None) };
        assert!(start(cfg).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Datenbanken liegen als `<name>.rdpdb` im Datenordner, frühere Fassungen unter
    /// `versions/<name>/<stamp>.rdpdb`.
    #[test]
    fn stores_as_rdpdb() {
        let s = start_test("rdpdb");
        let db = team("server-rdpdb");
        let bytes = std::fs::read(&*db).unwrap();
        let (code, _, body) = call(s.addr, "PUT", "/api/db/team/create", &[("X-Init-Token", "falsch")], &bytes);
        assert_eq!(code, 403, "{}", String::from_utf8_lossy(&body));
        let (code, _, body) = call(s.addr, "PUT", "/api/db/team/create", &[("X-Init-Token", "x"), ("X-Revision", "r1")], &bytes);
        assert_eq!(code, 200, "{}", String::from_utf8_lossy(&body));
        assert_eq!(json(&body)["revision"], "r1");
        assert!(s.dir.join("team.rdpdb").is_file());
        assert_eq!(std::fs::read_to_string(s.dir.join("team.rev")).unwrap(), "r1");
        assert!(!s.dir.join("team.upload").exists(), "Annahmedatei bleibt liegen");
        let (code, _, _) = call(s.addr, "PUT", "/api/db/team/create", &[("X-Init-Token", "x")], &bytes);
        assert_eq!(code, 409, "Überschreiben nur mit X-Overwrite");
        let (code, _, _) = call(s.addr, "PUT", "/api/db/team/create", &[("X-Init-Token", "x"), ("X-Overwrite", "1"), ("X-Revision", "r2")], &bytes);
        assert_eq!(code, 200);
        let old: Vec<String> = std::fs::read_dir(s.dir.join("versions").join("team")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert_eq!(old.len(), 1, "{old:?}");
        assert!(old[0].ends_with(".rdpdb") && old[0].len() == "20261211-100000000Z.rdpdb".len(), "{old:?}");
        let (code, _, body) = call(s.addr, "GET", "/api/db/team/exists", &[], b"");
        assert_eq!((code, json(&body)["exists"].as_bool()), (200, Some(true)));
    }

    /// Anmeldung mit `rdpm-auth|{db}|{nonce}`, dann Sperre, Hochladen mit Ausgangsfassung, Freigabe.
    #[test]
    fn login_lock_and_upload() {
        let s = start_test("login");
        let db = team("server-login");
        let (code, _, _) = call(s.addr, "PUT", "/api/db/team/create", &[("X-Init-Token", "x"), ("X-Revision", "r1")], &std::fs::read(&*db).unwrap());
        assert_eq!(code, 200);
        let (code, _, body) = call(s.addr, "GET", "/api/db/team/login-info?user=ADMIN", &[], b"");
        assert_eq!(code, 200);
        let info = json(&body);
        assert_eq!(info["user_id"], ADMIN);
        // Den OTP-Schlüssel liefert `/api/health`, nicht login-info
        assert!(info.get("otp_key").is_none() && info["uses_keyfile"] == false, "{info}");
        let nonce = json(&call(s.addr, "GET", &format!("/api/db/team/challenge?user_id={ADMIN}"), &[], b"").2)["nonce"].as_str().unwrap().to_string();
        let session = |domain: &str| {
            let sig = admin_key().sign(format!("{domain}|team|{nonce}").as_bytes()).to_bytes();
            let body = serde_json::json!({ "user_id": ADMIN, "nonce": nonce, "sig": hex(&sig) }).to_string();
            call(s.addr, "POST", "/api/db/team/session", &[("Content-Type", "application/json")], body.as_bytes())
        };
        // Signatur für ein anderes Programm mit demselben Aufbau gilt hier nicht (und verbraucht die Challenge nicht)
        assert_eq!(session("fremd-auth").0, 401);
        let (code, _, body) = session("rdpm-auth");
        assert_eq!(code, 200, "{}", String::from_utf8_lossy(&body));
        let v = json(&body);
        assert_eq!(v["username"], "admin");
        assert!(v["otp_ticket"].is_null(), "ohne otp_server kein Code und kein Ticket: {v}");
        assert_eq!(session("rdpm-auth").0, 401, "Challenge gilt nur einmal");
        let bearer = format!("Bearer {}", v["token"].as_str().unwrap());
        let auth = ("Authorization", bearer.as_str());
        assert_eq!(json(&call(s.addr, "GET", "/api/db/team/revision", &[auth], b"").2)["revision"], "r1");
        let (code, head, file) = call(s.addr, "GET", "/api/db/team/file", &[auth], b"");
        assert!(code == 200 && head.contains("X-Revision: r1\r\n") && file == std::fs::read(&*db).unwrap(), "{head}");

        let changed = edit(&db, "server-login-n", |c| {
            c.execute("UPDATE connections SET data = x'02' WHERE id = 'c1'", []).unwrap();
            audit(c, ADMIN, "admin", &admin_key(), "c1");
        });
        let bytes = std::fs::read(&*changed).unwrap();
        let upload = |base: &str, rev: &str| call(s.addr, "PUT", "/api/db/team/file", &[auth, ("X-Base-Revision", base), ("X-Revision", rev)], &bytes).0;
        assert_eq!(upload("r1", "r2"), 409, "ohne Sperre hochgeladen");
        assert_eq!(call(s.addr, "POST", "/api/db/team/lock", &[auth], b"").0, 200);
        assert_eq!(upload("alt", "r2"), 409, "veraltete Ausgangsfassung angenommen");
        assert_eq!(upload("r1", "r2"), 200);
        assert_eq!(std::fs::read(s.dir.join("team.rdpdb")).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(s.dir.join("versions").join("team")).unwrap().count(), 1);
        assert_eq!(call(s.addr, "DELETE", "/api/db/team/lock", &[auth], b"").0, 200);
        assert_eq!(upload("r2", "r3"), 409, "nach der Freigabe hochgeladen");
        assert_eq!(call(s.addr, "GET", "/api/db/team/revision", &[], b"").0, 401, "ohne Anmeldung");
    }

    /// Ein Upload, der nur die eigenen persönlichen Einstellungen ändert (Favoriten), ersetzt die
    /// Datei ohne Vorversion: sonst verdrängten Favoriten-Klicks die echten Vorversionen.
    #[test]
    fn prefs_only_upload_keeps_versions() {
        let s = start_test("prefsonly");
        let db = team("server-prefsonly");
        let (code, _, _) = call(s.addr, "PUT", "/api/db/team/create", &[("X-Init-Token", "x"), ("X-Revision", "r1")], &std::fs::read(&*db).unwrap());
        assert_eq!(code, 200);
        let (code, v) = admin_session(&s, serde_json::json!({}));
        assert_eq!(code, 200, "{v}");
        let bearer = format!("Bearer {}", v["token"].as_str().unwrap());
        let auth = ("Authorization", bearer.as_str());
        assert_eq!(call(s.addr, "POST", "/api/db/team/lock", &[auth], b"").0, 200);
        let upload = |file: &Path, base: &str, rev: &str| {
            let (code, _, body) = call(s.addr, "PUT", "/api/db/team/file", &[auth, ("X-Base-Revision", base), ("X-Revision", rev)], &std::fs::read(file).unwrap());
            assert_eq!(code, 200, "{rev}: {}", String::from_utf8_lossy(&body));
        };
        let versions = || -> Vec<(String, Vec<u8>)> {
            let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(s.dir.join("versions").join("team"))
                .unwrap()
                .map(|e| e.unwrap())
                .map(|e| (e.file_name().to_string_lossy().to_string(), std::fs::read(e.path()).unwrap()))
                .collect();
            v.sort();
            v
        };
        // Zwei echte Änderungen: zwei Vorversionen (r1 und r2), mehr behält `keep_versions: 2` nicht
        let real = |from: &Path, name: &str, data: &str| {
            edit(from, name, |c| {
                c.execute(&format!("UPDATE connections SET data = x'{data}' WHERE id = 'c1'"), []).unwrap();
                audit(c, ADMIN, "admin", &admin_key(), "c1");
            })
        };
        let r2 = real(&db, "server-prefsonly-r2", "02");
        upload(&r2, "r1", "r2");
        let r3 = real(&r2, "server-prefsonly-r3", "03");
        upload(&r3, "r2", "r3");
        let before = versions();
        assert_eq!(before.len(), 2);
        assert_eq!(before[0].1, std::fs::read(&*db).unwrap());
        assert_eq!(before[1].1, std::fs::read(&*r2).unwrap());
        // Mehrere reine Favoriten-Uploads: die Datei folgt, die Vorversionen bleiben
        let mut last = r3;
        for (i, rev) in ["r4", "r5", "r6"].iter().enumerate() {
            let next = edit(&last, &format!("server-prefsonly-{rev}"), |c| prefs_row_with(c, ADMIN, &admin_key(), DB_ID, &[0x60 + i as u8; 40]));
            upload(&next, &format!("r{}", i + 3), rev);
            assert_eq!(std::fs::read(s.dir.join("team.rdpdb")).unwrap(), std::fs::read(&*next).unwrap(), "{rev}");
            assert_eq!(std::fs::read_to_string(s.dir.join("team.rev")).unwrap(), *rev);
            last = next;
        }
        assert_eq!(versions(), before, "Favoriten haben Vorversionen verdrängt");
        // Eine echte Änderung danach legt wieder eine Vorversion an
        let r7 = real(&last, "server-prefsonly-r7", "07");
        upload(&r7, "r6", "r7");
        let after = versions();
        assert_eq!(after.len(), 2);
        assert_eq!(after[1].1, std::fs::read(&*last).unwrap());
    }

    /// Wer eine Sperre ablaufen lässt, statt sie freizugeben, darf `LOCK_BAR` lang nicht neu
    /// sperren. Der Server meldet das unterscheidbar (`barred`), nicht mit einem erfundenen Inhaber.
    #[test]
    fn expired_lock_is_reported_as_barred() {
        let s = start_test("sperrverbot");
        let db = team("server-sperrverbot");
        let (code, _, _) = call(s.addr, "PUT", "/api/db/team/create", &[("X-Init-Token", "x"), ("X-Revision", "r1")], &std::fs::read(&*db).unwrap());
        assert_eq!(code, 200);
        let nonce = json(&call(s.addr, "GET", &format!("/api/db/team/challenge?user_id={ADMIN}"), &[], b"").2)["nonce"].as_str().unwrap().to_string();
        let sig = admin_key().sign(format!("rdpm-auth|team|{nonce}").as_bytes()).to_bytes();
        let body = serde_json::json!({ "user_id": ADMIN, "nonce": nonce, "sig": hex(&sig) }).to_string();
        let (code, _, body) = call(s.addr, "POST", "/api/db/team/session", &[("Content-Type", "application/json")], body.as_bytes());
        assert_eq!(code, 200, "{}", String::from_utf8_lossy(&body));
        let bearer = format!("Bearer {}", json(&body)["token"].as_str().unwrap());
        let auth = ("Authorization", bearer.as_str());
        assert_eq!(call(s.addr, "POST", "/api/db/team/lock", &[auth], b"").0, 200);
        // Sperre ablaufen lassen, ohne sie freizugeben
        let past = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        s.state.lock().unwrap().locks.get_mut("team").expect("Sperre").expires = past;
        let (code, _, body) = call(s.addr, "POST", "/api/db/team/lock", &[auth], b"");
        assert_eq!(code, 423, "{}", String::from_utf8_lossy(&body));
        let v = json(&body);
        assert_eq!(v["barred"], true, "{v}");
        assert!(v.get("holder").is_none(), "kein erfundener Inhaber: {v}");
    }
}
