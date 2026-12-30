//! FTP and FTPS client on blocking sockets and rustls.
//!
//! What today's servers expect, and older clients get wrong:
//! - the TLS data connection resumes the control connection's TLS session (vsftpd
//!   `require_ssl_reuse`, FileZilla Server, ProFTPD): every connection of a session shares one
//!   rustls `ClientConfig`, whose session cache makes the data handshake a resumption;
//! - EPSV first, and a PASV reply that names a private or unroutable address is replaced by
//!   the control connection's peer (servers behind NAT);
//! - MLSD when the server offers it, `LIST -a` and then `LIST` otherwise;
//! - `OPTS UTF8 ON` when UTF8 is offered; names use the charset from the preferences
//!   (automatic: UTF-8, Windows-1252 for servers that send 8-bit names).

use crate::files::{mode_string, FileEntry};
use crate::remote::{Abort, LogKind, Logger, RemoteError, TrustRequest};
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsMode {
    None,
    Implicit,
    AuthSsl,
    AuthTls,
}

/// Settings from Preferences > Connection > FTP and the site's FTP/SSL tabs.
#[derive(Clone, Debug)]
pub struct Tweaks {
    /// "-a", "", "-al", "-la"
    pub list_params: String,
    /// 0 auto, 1 LIST, 2 MLSD, 3 STAT -l
    pub list_cmd: u8,
    pub no_feat: bool,
    /// Always connect PASV data to the control connection's address.
    pub site_ip_pasv: bool,
    pub port_range: Option<(u16, u16)>,
    pub custom_ip: Option<std::net::Ipv4Addr>,
    /// Resume uploads with APPE (else REST + STOR).
    pub appe: bool,
    /// Seite > FTP > Fortsetzen: 0 automatisch, 1 REST STREAM, 2 aus.
    pub resume: u8,
    /// NOOP während der Übertragung in diesem Abstand (Einstellungen > Keep Alives).
    pub noop_xfer: Option<Duration>,
    /// Keepalive, Puffer und QoS für Steuer- und Datenverbindungen.
    pub sock: crate::net::SockOpts,
    /// Proxy für Steuer- und Datenverbindungen (erzwingt den passiven Modus).
    pub proxy: Option<crate::proxy::Proxy>,
    /// MODE Z (zlib) für Liste, Download, Upload, wenn der Server es anbietet.
    pub z_list: bool,
    pub z_down: bool,
    pub z_up: bool,
    /// MODE Z bei Servern im lokalen Netz nicht verwenden.
    pub z_not_lan: bool,
    /// Seite > SSL: nach dem Login "Clear Command Channel".
    pub ccc: bool,
    /// Seite > SSL: Zertifikat im Datenkanal nicht gegen die Vertrauensliste prüfen.
    pub no_fp_data: bool,
    /// Seite > SSL > Verschlüsselungsverfahren (OpenSSL- oder rustls-Namen), leer = alle.
    pub tls_ciphers: String,
    /// Zeichensatz für Befehle, Antworten und Listen; `strict_cp`: immer genau dieser.
    pub charset: crate::charset::Charset,
    pub strict_cp: bool,
    pub account: String,
    pub secure_list: bool,
    pub secure_xfer: bool,
    /// Restart a transfer when no data came for this long.
    pub stall: Option<Duration>,
    pub post_login: Vec<String>,
    /// Lokale Adresse für Steuer- und Datenverbindungen (Socket an IP binden).
    pub bind_ip: Option<IpAddr>,
}

impl Default for Tweaks {
    fn default() -> Self {
        Tweaks {
            list_params: "-a".into(),
            list_cmd: 0,
            no_feat: false,
            site_ip_pasv: false,
            port_range: None,
            custom_ip: None,
            appe: false,
            resume: 0,
            noop_xfer: None,
            sock: crate::net::SockOpts::default(),
            proxy: None,
            z_list: false,
            z_down: false,
            z_up: false,
            z_not_lan: false,
            ccc: false,
            no_fp_data: false,
            tls_ciphers: String::new(),
            charset: crate::charset::Charset::Auto,
            strict_cp: false,
            account: String::new(),
            secure_list: true,
            secure_xfer: true,
            stall: None,
            post_login: Vec::new(),
            bind_ip: None,
        }
    }
}

pub struct FtpOptions {
    pub tw: Tweaks,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pass: String,
    pub tls: TlsMode,
    pub passive: bool,
    pub timeout: Duration,
    pub trusted: Vec<String>,
}

enum Conn {
    Empty,
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Conn {
    fn tcp(&self) -> Option<&TcpStream> {
        match self {
            Conn::Plain(s) => Some(s),
            Conn::Tls(s) => Some(s.get_ref()),
            Conn::Empty => None,
        }
    }

    /// Sitzungstickets abholen, die der Server auf der Datenverbindung geschickt hat. Mit TLS 1.3 gilt
    /// jedes nur einmal: ohne Nachschub ginge nach zwei Uploads keine Sitzungsübernahme mehr, die
    /// vsftpd und andere für jede Datenverbindung verlangen (522).
    fn take_tickets(&mut self, wait: Duration) {
        if let Conn::Tls(s) = self {
            if s.conn.protocol_version() != Some(rustls::ProtocolVersion::TLSv1_3) {
                return;
            }
            let _ = s.sock.set_read_timeout(Some(wait));
            let mut buf = [0u8; 1024];
            // Bis zum Ende, höchstens ein paar Runden: nach einem Upload kommt sonst nichts mehr
            for _ in 0..8 {
                if !matches!(s.read(&mut buf), Ok(n) if n > 0) {
                    break;
                }
            }
        }
    }

    /// Senden beenden. Geschlossen ist die Verbindung erst mit dem Ende von `self`.
    fn close(&mut self) {
        match self {
            Conn::Tls(s) => {
                s.conn.send_close_notify();
                let _ = s.flush();
                let _ = s.sock.shutdown(Shutdown::Write);
            }
            Conn::Plain(s) => {
                let _ = s.shutdown(Shutdown::Write);
            }
            Conn::Empty => {}
        }
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            Conn::Tls(s) => match s.read(buf) {
                // Many servers close the data socket without close_notify.
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
                r => r,
            },
            Conn::Empty => Ok(0),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            Conn::Tls(s) => s.write(buf),
            Conn::Empty => Err(io::Error::new(io::ErrorKind::NotConnected, "not connected")),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            Conn::Tls(s) => s.flush(),
            Conn::Empty => Ok(()),
        }
    }
}

pub struct Reply {
    pub code: u16,
    pub text: String,
}

impl Reply {
    fn ok(&self) -> bool {
        (200..400).contains(&self.code)
    }
    fn last_line(&self) -> &str {
        self.text.lines().last().unwrap_or("")
    }
}

#[derive(Default, Debug)]
struct Features {
    /// Der Server hat FEAT beantwortet (sonst weiß man nichts über REST).
    known: bool,
    /// MODE Z (zlib) im FEAT.
    modez: bool,
    mlsd: bool,
    utf8: bool,
    epsv: bool,
    size: bool,
    mdtm: bool,
    rest: bool,
    mfmt: bool,
}

pub struct Ftp {
    ctrl: Conn,
    rbuf: Vec<u8>,
    tls: Option<Arc<ClientConfig>>,
    /// TLS für Datenverbindungen (gleicher Sitzungsspeicher, ggf. ohne Fingerprint-Prüfung).
    data_tls: Option<Arc<ClientConfig>>,
    /// SSCN ON ist gesetzt (sicheres FXP, diese Seite ist TLS-Client im Datenkanal).
    sscn_on: bool,
    /// MODE Z ist gesetzt.
    z_on: bool,
    /// Servername (Datenverbindungen über den Proxy gehen zum Namen, nicht zur Proxy-Adresse).
    host_name: String,
    server_name: ServerName<'static>,
    peer: IpAddr,
    feats: Features,
    passive: bool,
    epsv_failed: bool,
    mlsd_failed: bool,
    list_a_failed: bool,
    timeout: Duration,
    log: Logger,
    pub cwd: String,
    pub last_raw_listing: String,
    ascii: bool,
    tw: Tweaks,
    /// Whether data connections are currently protected (PROT P).
    prot_private: bool,
    /// Während der Übertragung gesendete NOOPs, deren Antwort noch aussteht.
    noops_pending: u32,
    last_noop: Instant,
    /// Der Server hat Namen geliefert, die kein UTF-8 sind (Zeichensatz automatisch).
    legacy: bool,
}

struct TrustVerifier {
    inner: Arc<rustls::client::WebPkiServerVerifier>,
    trusted: Vec<String>,
    rejected: Arc<Mutex<Option<TrustRequest>>>,
    host: String,
}

impl std::fmt::Debug for TrustVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TrustVerifier")
    }
}

pub fn fingerprint(der: &[u8]) -> String {
    use sha2::Digest;
    let d = sha2::Sha256::digest(der);
    d.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

impl rustls::client::danger::ServerCertVerifier for TrustVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(end_entity, intermediates, server_name, ocsp, now) {
            Ok(v) => Ok(v),
            Err(e) => {
                let fp = fingerprint(end_entity.as_ref());
                if self.trusted.iter().any(|t| t.eq_ignore_ascii_case(&fp)) {
                    return Ok(rustls::client::danger::ServerCertVerified::assertion());
                }
                *self.rejected.lock().unwrap() = Some(TrustRequest {
                    host: self.host.clone(),
                    fingerprint: fp,
                    reason: e.to_string(),
                    host_key: None,
                });
                Err(e)
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// OpenSSL-Namen der Verfahren, die rustls (ring) kennt.
const OPENSSL_NAMES: [(&str, &str); 9] = [
    ("TLS_AES_256_GCM_SHA384", "TLS13_AES_256_GCM_SHA384"),
    ("TLS_AES_128_GCM_SHA256", "TLS13_AES_128_GCM_SHA256"),
    ("TLS_CHACHA20_POLY1305_SHA256", "TLS13_CHACHA20_POLY1305_SHA256"),
    ("ECDHE-ECDSA-AES256-GCM-SHA384", "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384"),
    ("ECDHE-ECDSA-AES128-GCM-SHA256", "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256"),
    ("ECDHE-ECDSA-CHACHA20-POLY1305", "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256"),
    ("ECDHE-RSA-AES256-GCM-SHA384", "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384"),
    ("ECDHE-RSA-AES128-GCM-SHA256", "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256"),
    ("ECDHE-RSA-CHACHA20-POLY1305", "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256"),
];

/// Seite > SSL > Verschlüsselungsverfahren: die genannten Verfahren (OpenSSL- oder
/// rustls-Namen, getrennt durch ":", "," oder Leerzeichen). Leer oder nichts Bekanntes: alle.
pub fn pick_suites(all: &[rustls::SupportedCipherSuite], list: &str) -> Vec<rustls::SupportedCipherSuite> {
    let wanted: Vec<String> = list
        .split([':', ',', ' ', ';'])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| OPENSSL_NAMES.iter().find(|(o, _)| o.eq_ignore_ascii_case(t)).map(|(_, r)| r.to_string()).unwrap_or_else(|| t.to_ascii_uppercase()))
        .collect();
    let picked: Vec<_> = all.iter().filter(|s| wanted.contains(&format!("{:?}", s.suite()))).copied().collect();
    if picked.is_empty() { all.to_vec() } else { picked }
}

/// Prüfer für Datenverbindungen mit "Fingerprint-Prüfung im Datenkanal aus": Signaturen
/// werden geprüft, das Zertifikat selbst nicht.
#[derive(Debug)]
struct AnyCert(Arc<rustls::client::WebPkiServerVerifier>);

impl rustls::client::danger::ServerCertVerifier for AnyCert {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// TLS für Steuer- und Datenverbindung. Die Datenkonfiguration teilt den Sitzungsspeicher
/// (vsftpd verlangt die Sitzungsübernahme), prüft mit `no_fp_data` aber kein Zertifikat.
/// rustls-Konfiguration mit eigenem Prüfer (WebPKI, dann angenommene Fingerabdrücke dieses
/// Hosts) für andere Protokolle; WebDAV übergibt sie an reqwest.
pub fn rustls_config(host: &str, trusted: Vec<String>, rejected: Arc<Mutex<Option<TrustRequest>>>) -> Result<Arc<ClientConfig>, RemoteError> {
    tls_config(host, trusted, rejected, "", false).map(|(c, _)| c)
}

fn tls_config(host: &str, trusted: Vec<String>, rejected: Arc<Mutex<Option<TrustRequest>>>, ciphers: &str, no_fp_data: bool) -> Result<(Arc<ClientConfig>, Arc<ClientConfig>), RemoteError> {
    let mut provider = rustls::crypto::ring::default_provider();
    provider.cipher_suites = pick_suites(&provider.cipher_suites, ciphers);
    let provider = Arc::new(provider);
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let inner = rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|e| RemoteError::Other(e.to_string()))?;
    let verifier = Arc::new(TrustVerifier { inner: inner.clone(), trusted, rejected, host: host.to_string() });
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| RemoteError::Other(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let cfg = Arc::new(cfg);
    let data = if no_fp_data {
        let mut d = (*cfg).clone();
        d.dangerous().set_certificate_verifier(Arc::new(AnyCert(inner)));
        Arc::new(d)
    } else {
        cfg.clone()
    };
    Ok((cfg, data))
}

/// Ein FTP-Befehl ist genau eine Zeile. CR, LF oder NUL im Text (mehrzeilige Zwischenablage
/// über %c, Dateiname mit Zeilenumbruch von einem anderen Server) würden einen zweiten Befehl
/// einschleusen, dessen Antwort danach jeder weiteren zugeordnet wäre.
pub fn check_line(c: &str) -> Result<(), RemoteError> {
    if c.contains(['\r', '\n', '\0']) {
        return Err(RemoteError::Other(crate::i18n::tr("Line break in command, not sent")));
    }
    Ok(())
}

/// Ziel der Datenverbindung zur PASV-Antwort: (Adresse, über den Hostnamen des Servers).
/// Ohne Proxy immer die Adresse der Steuerverbindung, wie curl: eine abweichende Adresse in
/// der Antwort könnte die Datenverbindung zu einem fremden Rechner lenken. Über einen Proxy
/// wie bisher der Hostname des Servers, wenn die Adresse privat, leer oder so eingestellt ist.
pub fn pasv_target(pasv: IpAddr, peer: IpAddr, site_ip_pasv: bool, proxy: bool) -> (IpAddr, bool) {
    if proxy {
        let to_host = site_ip_pasv || is_private(&pasv) || pasv.is_unspecified() || pasv != peer;
        return (pasv, to_host);
    }
    (peer, false)
}

/// Aktiver Modus: Datenverbindung nur vom Server selbst annehmen.
pub fn data_peer_ok(from: IpAddr, server: IpAddr) -> bool {
    let norm = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    };
    norm(from) == norm(server)
}

fn is_private(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local() || v.is_unspecified(),
        IpAddr::V6(v) => v.is_loopback() || v.is_unspecified() || (v.segments()[0] & 0xfe00) == 0xfc00,
    }
}


impl Ftp {
    fn can_resume(&self) -> bool {
        resume_allowed(self.tw.resume, self.feats.rest, self.feats.known)
    }

    pub fn connect(
        o: &FtpOptions,
        log: Logger,
        rejected: Arc<Mutex<Option<TrustRequest>>>,
    ) -> Result<Ftp, RemoteError> {
        log(LogKind::Info, crate::i18n::trf("Connecting to %s (ip = %s) Port: %s", &[&o.host, &o.host, &o.port.to_string()]));
        let tcp = match &o.tw.proxy {
            Some(p) => {
                log(LogKind::Info, format!("{} {} ({}:{})", p.kind.label(), p.name, p.host, p.port));
                crate::proxy::connect(p, &o.host, o.port, o.tw.bind_ip, o.timeout)?
            }
            None => crate::net::connect_host(&o.host, o.port, o.tw.bind_ip, o.timeout)?,
        };
        crate::net::apply(&tcp, &o.tw.sock);
        tcp.set_read_timeout(Some(o.timeout))?;
        tcp.set_write_timeout(Some(o.timeout))?;
        let _ = tcp.set_nodelay(true);
        let peer = tcp.peer_addr()?.ip();
        log(LogKind::Info, format!("{} {}", crate::i18n::tr("Connected to"), peer));
        let server_name = ServerName::try_from(o.host.clone())
            .map_err(|_| RemoteError::Other(format!("invalid host name {}", o.host)))?;
        let (tls, data_tls) = if o.tls != TlsMode::None {
            let (c, d) = tls_config(&o.host, o.trusted.clone(), rejected, &o.tw.tls_ciphers, o.tw.no_fp_data)?;
            (Some(c), Some(d))
        } else {
            (None, None)
        };
        let mut ftp = Ftp {
            ctrl: Conn::Plain(tcp),
            rbuf: Vec::new(),
            tls,
            server_name,
            peer,
            feats: Features::default(),
            // Durch einen Proxy geht nur passiv
            passive: o.passive || o.tw.proxy.is_some(),
            epsv_failed: false,
            mlsd_failed: false,
            list_a_failed: false,
            timeout: o.timeout,
            log,
            cwd: "/".into(),
            last_raw_listing: String::new(),
            ascii: false,
            tw: o.tw.clone(),
            prot_private: false,
            data_tls,
            sscn_on: false,
            z_on: false,
            host_name: o.host.clone(),
            noops_pending: 0,
            last_noop: Instant::now(),
            legacy: false,
        };
        if o.tls == TlsMode::Implicit {
            ftp.upgrade_ctrl()?;
        }
        let greet = ftp.read_reply()?;
        if greet.code != 220 {
            return Err(RemoteError::Server(greet.text));
        }
        if matches!(o.tls, TlsMode::AuthSsl | TlsMode::AuthTls) {
            let r = ftp.cmd(if o.tls == TlsMode::AuthTls { "AUTH TLS" } else { "AUTH SSL" })?;
            if r.code != 234 && r.code != 334 {
                return Err(RemoteError::Server(r.text));
            }
            ftp.upgrade_ctrl()?;
        }
        // Login
        let r = ftp.cmd(&format!("USER {}", o.user))?;
        if r.code == 331 || r.code == 332 {
            let mut r = ftp.cmd(&format!("PASS {}", o.pass))?;
            if r.code == 332 && !o.tw.account.is_empty() {
                r = ftp.cmd(&format!("ACCT {}", o.tw.account))?;
            }
            if r.code != 230 && r.code != 202 {
                return Err(RemoteError::Login(r.text));
            }
        } else if r.code != 230 {
            return Err(RemoteError::Login(r.text));
        }
        if ftp.tls.is_some() {
            let _ = ftp.cmd("PBSZ 0");
            let want = o.tw.secure_list || o.tw.secure_xfer;
            let r = ftp.cmd(if want { "PROT P" } else { "PROT C" })?;
            if r.ok() {
                ftp.prot_private = want;
            } else {
                (ftp.log)(LogKind::Error, r.text.clone());
            }
            if o.tw.ccc {
                ftp.clear_command_channel()?;
            }
        }
        let feat = if o.tw.no_feat { Reply { code: 0, text: String::new() } } else { ftp.cmd("FEAT")? };
        if feat.code == 211 {
            ftp.feats.known = true;
            for line in feat.text.lines() {
                let l = line.trim().to_ascii_uppercase();
                let l = l.trim_start_matches("211-").trim_start_matches("211 ").trim();
                if l.starts_with("MLSD") || l.starts_with("MLST") {
                    ftp.feats.mlsd = true;
                }
                match l.split_whitespace().next().unwrap_or("") {
                    "UTF8" => ftp.feats.utf8 = true,
                    "EPSV" => ftp.feats.epsv = true,
                    "SIZE" => ftp.feats.size = true,
                    "MDTM" => ftp.feats.mdtm = true,
                    "REST" => ftp.feats.rest = true,
                    "MFMT" => ftp.feats.mfmt = true,
                    "MODE" if l.contains(" Z") => ftp.feats.modez = true,
                    _ => {}
                }
            }
        }
        // Bei fest gewähltem 8-Bit-Zeichensatz bleibt der Server, wie er ist
        if ftp.feats.utf8 && matches!(ftp.tw.charset, crate::charset::Charset::Auto | crate::charset::Charset::Utf8) {
            let _ = ftp.cmd("OPTS UTF8 ON");
        }
        ftp.pwd()?;
        for c in o.tw.post_login.clone() {
            if !c.trim().is_empty() {
                let _ = ftp.cmd(c.trim());
            }
        }
        if !o.tw.post_login.is_empty() {
            ftp.pwd()?;
        }
        Ok(ftp)
    }

    /// Switch PROT P / PROT C so listings and transfers get the protection the site asks for.
    fn ensure_prot(&mut self, secure: bool) -> Result<(), RemoteError> {
        if self.tls.is_none() || self.prot_private == secure {
            return Ok(());
        }
        let r = self.cmd(if secure { "PROT P" } else { "PROT C" })?;
        if r.ok() {
            self.prot_private = secure;
        }
        Ok(())
    }

    fn upgrade_ctrl(&mut self) -> Result<(), RemoteError> {
        let cfg = self.tls.clone().ok_or_else(|| RemoteError::Other("no TLS".into()))?;
        let tcp = match std::mem::replace(&mut self.ctrl, Conn::Empty) {
            Conn::Plain(s) => s,
            other => {
                self.ctrl = other;
                return Ok(());
            }
        };
        let conn = ClientConnection::new(cfg, self.server_name.clone())
            .map_err(|e| RemoteError::Other(e.to_string()))?;
        let mut stream = StreamOwned::new(conn, tcp);
        while stream.conn.is_handshaking() {
            stream.conn.complete_io(&mut stream.sock).map_err(|e| self.tls_error(e))?;
        }
        if let (Some(v), Some(s)) = (stream.conn.protocol_version(), stream.conn.negotiated_cipher_suite()) {
            (self.log)(
                LogKind::Info,
                crate::i18n::trf("%s negotiation successful...", &[&format!("{v:?}")]) + &format!(" ({:?})", s.suite()),
            );
        }
        self.ctrl = Conn::Tls(Box::new(stream));
        Ok(())
    }

    fn tls_error(&self, e: io::Error) -> RemoteError {
        if e.to_string().contains("certificate") || e.to_string().contains("Certificate") {
            RemoteError::Untrusted(e.to_string())
        } else {
            RemoteError::Io(e)
        }
    }

    fn read_line(&mut self) -> Result<String, RemoteError> {
        loop {
            if let Some(pos) = self.rbuf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.rbuf.drain(..=pos).collect();
                let s = self.decode(&line);
                return Ok(s.trim_end_matches(['\r', '\n']).to_string());
            }
            let mut tmp = [0u8; 4096];
            let n = self.ctrl.read(&mut tmp).map_err(|e| self.tls_error(e))?;
            if n == 0 {
                return Err(RemoteError::Closed);
            }
            self.rbuf.extend_from_slice(&tmp[..n]);
        }
    }

    fn read_reply(&mut self) -> Result<Reply, RemoteError> {
        let first = self.read_line()?;
        (self.log)(LogKind::Reply, first.clone());
        let code: u16 = first.get(..3).and_then(|c| c.parse().ok()).unwrap_or(0);
        let mut text = first.clone();
        if first.as_bytes().get(3) == Some(&b'-') {
            let end = format!("{code} ");
            loop {
                let line = self.read_line()?;
                (self.log)(LogKind::Reply, line.clone());
                text.push('\n');
                text.push_str(&line);
                if line.starts_with(&end) || line == code.to_string() {
                    break;
                }
            }
        }
        if code == 421 {
            return Err(RemoteError::Server(text));
        }
        Ok(Reply { code, text })
    }

    pub fn cmd(&mut self, c: &str) -> Result<Reply, RemoteError> {
        check_line(c)?;
        let shown = if c.starts_with("PASS ") { "PASS (hidden)".to_string() } else { c.to_string() };
        (self.log)(LogKind::Command, shown);
        let bytes = crate::charset::encode(c, send_charset(self.tw.charset, self.legacy, self.feats.utf8));
        self.ctrl.write_all(&bytes)?;
        self.ctrl.write_all(b"\r\n")?;
        self.ctrl.flush()?;
        self.read_reply()
    }

    pub fn pwd(&mut self) -> Result<String, RemoteError> {
        let r = self.cmd("PWD")?;
        if r.code == 257 {
            let l = r.last_line();
            if let (Some(a), Some(b)) = (l.find('"'), l.rfind('"')) {
                if b > a {
                    self.cwd = l[a + 1..b].replace("\"\"", "\"");
                }
            }
        }
        Ok(self.cwd.clone())
    }

    pub fn cd(&mut self, path: &str) -> Result<String, RemoteError> {
        let r = self.cmd(&format!("CWD {path}"))?;
        if !r.ok() {
            return Err(RemoteError::Server(r.text));
        }
        self.pwd()
    }

    pub fn cdup(&mut self) -> Result<String, RemoteError> {
        let r = self.cmd("CDUP")?;
        if !r.ok() {
            let r = self.cmd("CWD ..")?;
            if !r.ok() {
                return Err(RemoteError::Server(r.text));
            }
        }
        self.pwd()
    }

    fn set_type(&mut self, ascii: bool) -> Result<(), RemoteError> {
        let r = self.cmd(if ascii { "TYPE A" } else { "TYPE I" })?;
        if !r.ok() {
            return Err(RemoteError::Server(r.text));
        }
        self.ascii = ascii;
        Ok(())
    }

    fn local_ip(&self) -> Option<IpAddr> {
        self.ctrl.tcp().and_then(|s| s.local_addr().ok()).map(|a| a.ip())
    }

    /// Open the data connection and send `command`; returns the data stream once the
    /// server answered 125/150.
    fn data_cmd(&mut self, command: &str) -> Result<Conn, RemoteError> {
        enum Prep {
            Connected(TcpStream),
            Listening(TcpListener),
        }
        let prep = if self.passive {
            let mut addr: Option<SocketAddr> = None;
            // Über den Proxy: Datenverbindung zum Servernamen statt zur (Proxy-)Adresse
            let mut to_host = false;
            if self.feats.epsv && !self.epsv_failed {
                let r = self.cmd("EPSV")?;
                if r.code == 229 {
                    if let Some(port) = parse_epsv(&r.text) {
                        addr = Some(SocketAddr::new(self.peer, port));
                        to_host = true;
                    }
                } else {
                    self.epsv_failed = true;
                }
            }
            if addr.is_none() {
                let r = self.cmd("PASV")?;
                if r.code != 227 {
                    return Err(RemoteError::Server(r.text));
                }
                let (ip, port) = parse_pasv(&r.text).ok_or_else(|| RemoteError::Server(r.text.clone()))?;
                let pasv = IpAddr::V4(ip);
                let (ip, host) = pasv_target(pasv, self.peer, self.tw.site_ip_pasv, self.tw.proxy.is_some());
                to_host = host;
                if ip != pasv {
                    (self.log)(LogKind::Info, format!("PASV {pasv} -> {ip}"));
                }
                addr = Some(SocketAddr::new(ip, port));
            }
            let addr = addr.unwrap();
            (self.log)(LogKind::Info, crate::i18n::trf("Opening data connection IP: %s PORT: %s", &[&addr.ip().to_string(), &addr.port().to_string()]));
            let s = match &self.tw.proxy {
                Some(p) => {
                    let target = if to_host { self.host_name.clone() } else { addr.ip().to_string() };
                    crate::proxy::connect(p, &target, addr.port(), self.tw.bind_ip, self.timeout)?
                }
                None => crate::net::connect_bound(&addr, self.tw.bind_ip, self.timeout)?,
            };
            crate::net::apply(&s, &self.tw.sock);
            Prep::Connected(s)
        } else {
            let ip = self.local_ip().unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
            let l = match self.tw.port_range {
                Some((lo, hi)) => (lo..=hi.max(lo)).find_map(|p| TcpListener::bind((ip, p)).ok()).ok_or_else(|| RemoteError::Other(format!("no free local port in {lo}-{hi}")))?,
                None => TcpListener::bind((ip, 0))?,
            };
            let port = l.local_addr()?.port();
            let shown = match (self.tw.custom_ip, ip) {
                (Some(c), IpAddr::V4(_)) => IpAddr::V4(c),
                _ => ip,
            };
            let r = match shown {
                IpAddr::V4(v4) => {
                    let o = v4.octets();
                    self.cmd(&format!("PORT {},{},{},{},{},{}", o[0], o[1], o[2], o[3], port >> 8, port & 0xff))?
                }
                IpAddr::V6(v6) => self.cmd(&format!("EPRT |2|{v6}|{port}|"))?,
            };
            if !r.ok() {
                return Err(RemoteError::Server(r.text));
            }
            Prep::Listening(l)
        };
        let r = self.cmd(command)?;
        if r.code != 125 && r.code != 150 {
            return Err(RemoteError::Server(r.text));
        }
        let tcp = match prep {
            Prep::Connected(s) => s,
            Prep::Listening(l) => {
                l.set_nonblocking(true)?;
                let start = Instant::now();
                loop {
                    match l.accept() {
                        Ok((s, from)) if !data_peer_ok(from.ip(), self.peer) => {
                            // nicht vom Server: verwerfen und weiter auf den Server warten
                            (self.log)(LogKind::Error, format!("{}: {}", crate::i18n::tr("Data connection from a foreign address refused"), from.ip()));
                            drop(s);
                        }
                        Ok((s, _)) => {
                            s.set_nonblocking(false)?;
                            crate::net::apply(&s, &self.tw.sock);
                            break s;
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            if start.elapsed() > self.timeout {
                                return Err(RemoteError::Other("data connection timeout".into()));
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
            }
        };
        tcp.set_read_timeout(Some(self.tw.stall.unwrap_or(self.timeout)))?;
        tcp.set_write_timeout(Some(self.tw.stall.unwrap_or(self.timeout)))?;
        if let (Some(cfg), true) = (self.data_tls.clone(), self.prot_private) {
            let conn = ClientConnection::new(cfg, self.server_name.clone())
                .map_err(|e| RemoteError::Other(e.to_string()))?;
            let mut s = StreamOwned::new(conn, tcp);
            while s.conn.is_handshaking() {
                s.conn.complete_io(&mut s.sock).map_err(|e| self.tls_error(e))?;
            }
            Ok(Conn::Tls(Box::new(s)))
        } else {
            Ok(Conn::Plain(tcp))
        }
    }

    /// MODE Z oder MODE S für die nächste Datenverbindung. Z nur, wenn gewünscht, vom Server
    /// angeboten und (mit "im LAN aus") der Server nicht im lokalen Netz steht.
    fn set_mode_z(&mut self, want: bool) -> Result<bool, RemoteError> {
        let on = want && self.feats.modez && !(self.tw.z_not_lan && crate::net::is_lan(&self.peer));
        if on != self.z_on {
            let r = self.cmd(if on { "MODE Z" } else { "MODE S" })?;
            if r.ok() {
                self.z_on = on;
            }
        }
        Ok(self.z_on)
    }

    /// Bytes vom Server als Text; merkt sich, ob der Server 8-Bit-Namen schickt.
    fn decode(&mut self, bytes: &[u8]) -> String {
        if crate::charset::is_legacy(bytes) {
            self.legacy = true;
        }
        crate::charset::decode(bytes, self.tw.charset, self.tw.strict_cp)
    }

    /// NOOP während der Übertragung (Einstellungen > Keep Alives), ohne auf die Antwort zu warten.
    fn noop_tick(&mut self) {
        let Some(every) = self.tw.noop_xfer else { return };
        if self.last_noop.elapsed() < every {
            return;
        }
        self.last_noop = Instant::now();
        (self.log)(LogKind::Command, "NOOP".into());
        if self.ctrl.write_all(b"NOOP\r\n").and_then(|_| self.ctrl.flush()).is_ok() {
            self.noops_pending += 1;
        }
    }

    /// Antworten auf NOOPs, die erst nach dem Abschluss kommen, abholen, damit keine
    /// verirrte 200 beim nächsten Befehl landet.
    fn drain_noops(&mut self) {
        if self.noops_pending == 0 {
            return;
        }
        if let Some(t) = self.ctrl.tcp() {
            let _ = t.set_read_timeout(Some(Duration::from_secs(2)));
        }
        while self.noops_pending > 0 {
            match self.read_reply() {
                Ok(r) if r.code == 200 => self.noops_pending -= 1,
                _ => break,
            }
        }
        self.noops_pending = 0;
        if let Some(t) = self.ctrl.tcp() {
            let _ = t.set_read_timeout(Some(self.timeout));
        }
    }

    fn finish_data(&mut self, mut data: Conn) -> Result<Reply, RemoteError> {
        // `data` bleibt bis zur Antwort offen: beim Schließen mit Ungelesenem (Sitzungstickets von
        // TLS 1.3) bräche TCP hart ab, und der Server verlöre das Ende der Datei
        data.close();
        let mut r = self.read_reply()?;
        // Sofort beantwortete NOOPs kommen vor dem Abschluss
        while r.code == 200 && self.noops_pending > 0 {
            self.noops_pending -= 1;
            r = self.read_reply()?;
        }
        self.drain_noops();
        data.take_tickets(Duration::from_secs(1));
        if r.code >= 400 {
            return Err(RemoteError::Server(r.text));
        }
        Ok(r)
    }

    pub fn list(&mut self) -> Result<Vec<FileEntry>, RemoteError> {
        self.set_type(true)?;
        self.ensure_prot(self.tw.secure_list)?;
        self.set_mode_z(self.tw.z_list)?;
        let mut use_mlsd = match self.tw.list_cmd {
            1 | 3 => false,
            2 => !self.mlsd_failed,
            _ => self.feats.mlsd && !self.mlsd_failed,
        };
        let list_plain = if self.tw.list_cmd == 3 { "STAT -l".to_string() } else { "LIST".to_string() };
        let list_with = if self.tw.list_params.is_empty() { list_plain.clone() } else { format!("{list_plain} {}", self.tw.list_params) };
        loop {
            let command = if use_mlsd {
                "MLSD".to_string()
            } else if !self.list_a_failed {
                list_with.clone()
            } else {
                list_plain.clone()
            };
            let mut data = match self.data_cmd(&command) {
                Ok(d) => d,
                Err(RemoteError::Server(t)) if use_mlsd => {
                    let _ = t;
                    self.mlsd_failed = true;
                    use_mlsd = false;
                    continue;
                }
                Err(RemoteError::Server(t)) if command == list_with && list_with != list_plain => {
                    let _ = t;
                    self.list_a_failed = true;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let mut buf = Vec::new();
            data.read_to_end(&mut buf)?;
            if self.z_on {
                let mut out = Vec::new();
                flate2::read::ZlibDecoder::new(&buf[..]).read_to_end(&mut out)?;
                buf = out;
            }
            self.finish_data(data)?;
            let text = self.decode(&buf);
            self.last_raw_listing = text.clone();
            let entries: Vec<FileEntry> = text
                .lines()
                .filter_map(|l| if use_mlsd { parse_mlsd(l) } else { parse_list(l) })
                .filter(|e| e.name != "." && e.name != "..")
                .collect();
            (self.log)(LogKind::Info, crate::i18n::trf("List Complete: %s bytes", &[&buf.len().to_string()]));
            return Ok(entries);
        }
    }

    pub fn size(&mut self, path: &str) -> Option<u64> {
        if !self.feats.size {
            return None;
        }
        let r = self.cmd(&format!("SIZE {path}")).ok()?;
        (r.code == 213).then(|| r.last_line().get(4..)?.trim().parse().ok()).flatten()
    }

    pub fn mdtm(&mut self, path: &str) -> Option<NaiveDateTime> {
        if !self.feats.mdtm {
            return None;
        }
        let r = self.cmd(&format!("MDTM {path}")).ok()?;
        if r.code != 213 {
            return None;
        }
        parse_fact_time(r.last_line().get(4..)?.trim())
    }

    pub fn download(
        &mut self,
        remote: &str,
        local: &std::path::Path,
        ascii: bool,
        resume_from: u64,
        limit_kbs: u64,
        abort: &Abort,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), RemoteError> {
        self.set_type(ascii)?;
        self.ensure_prot(self.tw.secure_xfer)?;
        let mtime = self.mdtm(remote);
        let resume_from = if self.can_resume() { resume_from } else { 0 };
        let mut offset = 0;
        if resume_from > 0 && !ascii {
            let r = self.cmd(&format!("REST {resume_from}"))?;
            if r.code == 350 {
                offset = resume_from;
            }
        }
        let z = self.set_mode_z(self.tw.z_down)?;
        let mut data = self.data_cmd(&format!("RETR {remote}"))?;
        let mut file = if offset > 0 {
            std::fs::OpenOptions::new().append(true).open(local)?
        } else {
            std::fs::File::create(local)?
        };
        let mut src: Box<dyn Read + '_> = if z { Box::new(flate2::read::ZlibDecoder::new(&mut data)) } else { Box::new(&mut data) };
        let mut buf = vec![0u8; 64 * 1024];
        self.last_noop = Instant::now();
        let mut done = offset;
        let mut throttle = Throttle::new(limit_kbs);
        loop {
            if abort.is_set() {
                drop(src);
                drop(data);
                let _ = self.cmd("ABOR");
                let _ = self.read_reply();
                return Err(RemoteError::Aborted);
            }
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            done += n as u64;
            progress(done);
            throttle.wait(n);
            self.noop_tick();
        }
        file.flush()?;
        if let Some(t) = mtime {
            set_file_time(&file, t);
        }
        drop(file);
        drop(src);
        self.finish_data(data)?;
        Ok(())
    }

    pub fn upload(
        &mut self,
        local: &std::path::Path,
        remote: &str,
        ascii: bool,
        resume_from: u64,
        limit_kbs: u64,
        abort: &Abort,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), RemoteError> {
        use std::io::Seek;
        self.set_type(ascii)?;
        self.ensure_prot(self.tw.secure_xfer)?;
        let mut file = std::fs::File::open(local)?;
        let mtime = file.metadata().ok().and_then(|m| m.modified().ok());
        let resume_from = if self.can_resume() { resume_from } else { 0 };
        let command = if resume_from > 0 && !ascii {
            file.seek(io::SeekFrom::Start(resume_from))?;
            if self.tw.appe {
                format!("APPE {remote}")
            } else {
                let r = self.cmd(&format!("REST {resume_from}"))?;
                if r.code != 350 {
                    return Err(RemoteError::Server(r.text));
                }
                format!("STOR {remote}")
            }
        } else {
            format!("STOR {remote}")
        };
        let z = self.set_mode_z(self.tw.z_up)?;
        let mut data = self.data_cmd(&command)?;
        let mut sink = if z { Sink::Z(flate2::write::ZlibEncoder::new(&mut data, flate2::Compression::default())) } else { Sink::Plain(&mut data) };
        let mut buf = vec![0u8; 64 * 1024];
        self.last_noop = Instant::now();
        let mut done = if resume_from > 0 && !ascii { resume_from } else { 0 };
        let mut throttle = Throttle::new(limit_kbs);
        loop {
            if abort.is_set() {
                drop(sink);
                data.take_tickets(Duration::from_millis(200));
                drop(data);
                let _ = self.cmd("ABOR");
                let _ = self.read_reply();
                return Err(RemoteError::Aborted);
            }
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            sink.write_all(&buf[..n])?;
            done += n as u64;
            progress(done);
            throttle.wait(n);
            self.noop_tick();
        }
        sink.finish()?;
        data.flush()?;
        self.finish_data(data)?;
        if let (true, Some(t)) = (self.feats.mfmt, mtime) {
            let dt: chrono::DateTime<chrono::Utc> = t.into();
            let _ = self.cmd(&format!("MFMT {} {}", dt.format("%Y%m%d%H%M%S"), remote));
        }
        Ok(())
    }

    pub fn mkdir(&mut self, path: &str) -> Result<(), RemoteError> {
        let r = self.cmd(&format!("MKD {path}"))?;
        if !r.ok() {
            return Err(RemoteError::Server(r.text));
        }
        Ok(())
    }

    pub fn rmdir(&mut self, path: &str) -> Result<(), RemoteError> {
        let r = self.cmd(&format!("RMD {path}"))?;
        if !r.ok() {
            return Err(RemoteError::Server(r.text));
        }
        Ok(())
    }

    pub fn delete(&mut self, path: &str) -> Result<(), RemoteError> {
        let r = self.cmd(&format!("DELE {path}"))?;
        if !r.ok() {
            return Err(RemoteError::Server(r.text));
        }
        Ok(())
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), RemoteError> {
        let r = self.cmd(&format!("RNFR {from}"))?;
        if r.code != 350 {
            return Err(RemoteError::Server(r.text));
        }
        let r = self.cmd(&format!("RNTO {to}"))?;
        if !r.ok() {
            return Err(RemoteError::Server(r.text));
        }
        Ok(())
    }

    pub fn chmod(&mut self, path: &str, mode: u32) -> Result<(), RemoteError> {
        let r = self.cmd(&format!("SITE CHMOD {mode:o} {path}"))?;
        if !r.ok() {
            return Err(RemoteError::Server(r.text));
        }
        Ok(())
    }

    /// Before FXP: binary mode, and for TLS sessions ask the server to take the client role
    /// in the data handshake (SSCN); without SSCN the data channel falls back to clear text.
    /// FXP vorbereiten. Mit TLS entweder verschlüsselt (`secure`: PROT P; `sscn`: diese Seite
    /// ist im Datenkanal TLS-Client, SSCN ON) oder im Klartext (PROT C).
    pub fn fxp_prepare(&mut self, secure: bool, sscn: bool) -> Result<(), RemoteError> {
        self.set_type(false)?;
        self.set_mode_z(false)?;
        if self.tls.is_none() {
            return Ok(());
        }
        if secure && sscn {
            let r = self.cmd("SSCN ON")?;
            if !r.ok() {
                return Err(RemoteError::Server(format!("{} ({})", r.text, crate::i18n::tr("server does not support secure site to site transfers"))));
            }
            self.sscn_on = true;
        }
        self.ensure_prot(secure)
    }

    /// Nach FXP: SSCN wieder aus. PROT stellt die nächste Übertragung bzw. Liste selbst ein.
    fn fxp_finish(&mut self) {
        if std::mem::take(&mut self.sscn_on) {
            let _ = self.cmd("SSCN OFF");
        }
    }

    /// CCC: TLS auf der Steuerverbindung sauber beenden (close_notify) und im Klartext
    /// weiterarbeiten. Datenverbindungen bleiben wie mit PROT eingestellt.
    fn clear_command_channel(&mut self) -> Result<(), RemoteError> {
        let r = self.cmd("CCC")?;
        if !r.ok() {
            (self.log)(LogKind::Error, r.text);
            return Ok(());
        }
        match std::mem::replace(&mut self.ctrl, Conn::Empty) {
            Conn::Tls(mut s) => {
                s.conn.send_close_notify();
                let _ = s.conn.complete_io(&mut s.sock);
                // close_notify des Servers abholen, dann geht es auf der TCP-Verbindung weiter
                let _ = s.sock.set_read_timeout(Some(Duration::from_secs(3)));
                let mut buf = [0u8; 512];
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                }
                let _ = s.sock.set_read_timeout(Some(self.timeout));
                self.ctrl = Conn::Plain(s.sock);
                (self.log)(LogKind::Info, crate::i18n::tr("Command channel is now unencrypted (CCC)"));
            }
            other => self.ctrl = other,
        }
        Ok(())
    }

    pub fn read_final(&mut self) -> Result<(), RemoteError> {
        let r = self.read_reply()?;
        self.fxp_finish();
        if r.code >= 400 {
            return Err(RemoteError::Server(r.text));
        }
        Ok(())
    }

    pub fn set_timeout(&mut self, t: Duration) {
        if let Some(s) = self.ctrl.tcp() {
            let _ = s.set_read_timeout(Some(t));
        }
    }

    pub fn restore_timeout(&mut self) {
        let t = self.timeout;
        self.set_timeout(t);
    }

    pub fn raw(&mut self, c: &str) -> Result<String, RemoteError> {
        Ok(self.cmd(c)?.text)
    }

    pub fn noop(&mut self) -> Result<(), RemoteError> {
        self.cmd("NOOP").map(|_| ())
    }

    pub fn quit(mut self) {
        let _ = self.cmd("QUIT");
        std::mem::replace(&mut self.ctrl, Conn::Empty).close();
    }
}

pub struct Throttle {
    limit: u64,
    start: Instant,
    bytes: u64,
}

impl Throttle {
    pub fn new(limit_kbs: u64) -> Self {
        Throttle { limit: limit_kbs * 1024, start: Instant::now(), bytes: 0 }
    }
    pub fn wait(&mut self, n: usize) {
        if self.limit == 0 {
            return;
        }
        self.bytes += n as u64;
        let should = Duration::from_secs_f64(self.bytes as f64 / self.limit as f64);
        let el = self.start.elapsed();
        if should > el {
            std::thread::sleep(should - el);
        }
    }
}

pub fn set_file_time(file: &std::fs::File, t: NaiveDateTime) {
    let utc = chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(t, chrono::Utc);
    let st: std::time::SystemTime = utc.into();
    let _ = file.set_modified(st);
}

fn parse_epsv(text: &str) -> Option<u16> {
    let start = text.find("(|||")? + 4;
    let end = text[start..].find('|')? + start;
    text[start..end].parse().ok()
}

fn parse_pasv(text: &str) -> Option<(std::net::Ipv4Addr, u16)> {
    let start = text.find('(').map(|i| i + 1).unwrap_or(4.min(text.len()));
    let nums: Vec<u16> = text[start..]
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .take(6)
        .filter_map(|s| s.parse().ok())
        .collect();
    if nums.len() < 6 {
        return None;
    }
    let ip = std::net::Ipv4Addr::new(nums[0] as u8, nums[1] as u8, nums[2] as u8, nums[3] as u8);
    Some((ip, nums[4] * 256 + nums[5]))
}

/// "YYYYMMDDHHMMSS[.sss]" in UTC as MLSD and MDTM send it, shown in local time.
fn parse_fact_time(s: &str) -> Option<NaiveDateTime> {
    let s = s.split('.').next()?;
    let t = NaiveDateTime::parse_from_str(s, "%Y%m%d%H%M%S").ok()?;
    Some(crate::files::utc_to_local_now_offset(t))
}

pub fn parse_mlsd(line: &str) -> Option<FileEntry> {
    let (facts, name) = line.split_once(' ')?;
    let mut e = FileEntry { name: name.to_string(), ..Default::default() };
    let mut mode = None;
    for fact in facts.split(';') {
        let Some((k, v)) = fact.split_once('=') else { continue };
        match k.to_ascii_lowercase().as_str() {
            "type" => {
                let v = v.to_ascii_lowercase();
                if v == "cdir" || v == "pdir" {
                    return None;
                }
                e.is_link = v.contains("link");
                e.is_dir = v == "dir" || e.is_link;
            }
            "size" | "sizd" => e.size = v.parse().unwrap_or(0),
            "modify" => e.modified = parse_fact_time(v),
            "unix.mode" => mode = u32::from_str_radix(v, 8).ok(),
            "unix.owner" | "unix.ownername" => e.owner = v.to_string(),
            "unix.group" | "unix.groupname" => e.group = v.to_string(),
            "perm" if mode.is_none() => e.attrib = v.to_string(),
            _ => {}
        }
    }
    if e.is_dir {
        e.size = 0;
    }
    if let Some(m) = mode {
        e.attrib = mode_string(m, e.is_dir, e.is_link);
    }
    Some(e)
}

fn month(m: &str) -> Option<u32> {
    let m = m.to_ascii_lowercase();
    let names = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    names.iter().position(|n| m.starts_with(n)).map(|i| i as u32 + 1).or_else(|| {
        // German servers: Mär, Mai, Okt, Dez
        match m.as_str() {
            "mär" | "mrz" => Some(3),
            "mai" => Some(5),
            "okt" => Some(10),
            "dez" => Some(12),
            _ => None,
        }
    })
}

/// Unix `ls -l` and Windows/IIS DOS-style listings.
pub fn parse_list(line: &str) -> Option<FileEntry> {
    let line = line.trim_end();
    if line.is_empty() || line.starts_with("total ") {
        return None;
    }
    let first = line.chars().next()?;
    if first.is_ascii_digit() {
        return parse_dos(line);
    }
    if !"-dlbcps".contains(first) {
        return None;
    }
    // perms links owner group size month day time/year name
    let mut parts = Vec::new();
    let mut rest = line;
    for _ in 0..8 {
        rest = rest.trim_start();
        let end = rest.find(' ').unwrap_or(rest.len());
        parts.push(&rest[..end]);
        rest = &rest[end..];
    }
    let mut name = rest.strip_prefix(' ').unwrap_or(rest).to_string();
    // Some servers omit the group column: then parts[4] is the month.
    let (owner, group, size_s, mon, day, ty) = if month(parts[5]).is_some() {
        (parts[2], parts[3], parts[4], parts[5], parts[6], parts[7])
    } else if month(parts[4]).is_some() {
        name = format!("{} {}", parts[7], name).trim().to_string();
        (parts[2], "", parts[3], parts[4], parts[5], parts[6])
    } else {
        return None;
    };
    let perms = parts[0];
    let is_link = first == 'l';
    if is_link {
        if let Some(i) = name.find(" -> ") {
            name.truncate(i);
        }
    }
    let m = month(mon)?;
    let d: u32 = day.parse().ok()?;
    let now = chrono::Local::now().naive_local();
    let modified = if let Some((h, mi)) = ty.split_once(':') {
        let mut year = now.date().year_ce().1 as i32;
        let candidate = NaiveDate::from_ymd_opt(year, m, d)?;
        if candidate > now.date() + chrono::Duration::days(1) {
            year -= 1;
        }
        NaiveDate::from_ymd_opt(year, m, d)?.and_time(NaiveTime::from_hms_opt(h.parse().ok()?, mi.parse().ok()?, 0)?)
    } else {
        NaiveDate::from_ymd_opt(ty.parse().ok()?, m, d)?.and_hms_opt(0, 0, 0)?
    };
    Some(FileEntry {
        name,
        is_dir: first == 'd' || is_link,
        is_link,
        size: if first == 'd' { 0 } else { size_s.parse().unwrap_or(0) },
        modified: Some(modified),
        owner: owner.to_string(),
        group: group.to_string(),
        attrib: perms.to_string(),
        ..Default::default()
    })
}

fn parse_dos(line: &str) -> Option<FileEntry> {
    // 01-31-24  10:15AM       <DIR>          folder
    let mut it = line.split_whitespace();
    let date = it.next()?;
    let time = it.next()?;
    let size_or_dir = it.next()?;
    let pos = line.find(size_or_dir)? + size_or_dir.len();
    let name = line[pos..].trim_start().to_string();
    let date = NaiveDate::parse_from_str(date, "%m-%d-%y")
        .or_else(|_| NaiveDate::parse_from_str(date, "%m-%d-%Y"))
        .ok()?;
    let time = NaiveTime::parse_from_str(time, "%I:%M%p")
        .or_else(|_| NaiveTime::parse_from_str(time, "%H:%M"))
        .ok()?;
    let is_dir = size_or_dir.eq_ignore_ascii_case("<DIR>");
    Some(FileEntry {
        name,
        is_dir,
        size: if is_dir { 0 } else { size_or_dir.replace(',', "").parse().unwrap_or(0) },
        modified: Some(date.and_time(time)),
        ..Default::default()
    })
}

use chrono::Datelike;

/// Ziel eines Uploads: direkt oder durch zlib (MODE Z).
enum Sink<'a> {
    Plain(&'a mut Conn),
    Z(flate2::write::ZlibEncoder<&'a mut Conn>),
}

impl Sink<'_> {
    fn write_all(&mut self, b: &[u8]) -> io::Result<()> {
        match self {
            Sink::Plain(c) => c.write_all(b),
            Sink::Z(z) => z.write_all(b),
        }
    }

    fn finish(self) -> io::Result<()> {
        match self {
            Sink::Plain(_) => Ok(()),
            Sink::Z(z) => z.finish().map(|_| ()),
        }
    }
}

/// Zeichensatz zum Senden. Automatisch: UTF-8, außer der Server hat 8-Bit-Namen geliefert und
/// bietet kein UTF8 an, dann Windows-1252 (sonst fände CWD Umlautordner nicht).
pub fn send_charset(cs: crate::charset::Charset, legacy: bool, feat_utf8: bool) -> crate::charset::Charset {
    use crate::charset::Charset;
    match cs {
        Charset::Auto if legacy && !feat_utf8 => Charset::Win1252,
        c => c,
    }
}

/// Fortsetzen erlaubt? `mode` aus Seite > FTP > Fortsetzen (0 automatisch, 1 REST STREAM,
/// 2 aus). Automatisch: wenn FEAT REST nennt, oder wenn FEAT nichts sagt (dann versuchen).
pub fn resume_allowed(mode: u8, feat_rest: bool, feat_known: bool) -> bool {
    match mode {
        1 => true,
        2 => false,
        _ => feat_rest || !feat_known,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasv_never_leads_away_from_the_server() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let server = ip("203.0.113.10");
        assert_eq!(pasv_target(ip("203.0.113.10"), server, false, false), (server, false), "gleiche Adresse");
        assert_eq!(pasv_target(ip("198.51.100.7"), server, false, false), (server, false), "fremde öffentliche Adresse: zum Server");
        assert_eq!(pasv_target(ip("192.168.1.1"), server, false, false), (server, false), "privat hinter NAT: zum Server");
        assert_eq!(pasv_target(ip("0.0.0.0"), server, false, false), (server, false));
        let lan = ip("192.168.10.5");
        assert_eq!(pasv_target(ip("192.168.10.6"), lan, false, false), (lan, false), "auch im LAN nur zum Server");
        assert_eq!(pasv_target(ip("10.0.0.9"), server, false, true), (ip("10.0.0.9"), true), "über Proxy: Hostname des Servers");
    }

    #[test]
    fn active_mode_takes_data_only_from_the_server() {
        let a = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(data_peer_ok(a("203.0.113.10"), a("203.0.113.10")));
        assert!(!data_peer_ok(a("198.51.100.7"), a("203.0.113.10")));
        assert!(data_peer_ok(a("::ffff:203.0.113.10"), a("203.0.113.10")), "IPv4 in IPv6-Form");
    }

    #[test]
    fn a_command_is_exactly_one_line() {
        assert!(check_line("SITE MSG pat hallo").is_ok());
        assert!(check_line("STOR Größe.txt").is_ok());
        // mehrzeilige Zwischenablage über %c, Dateiname mit Zeilenumbruch über FXP
        for bad in ["SITE MSG a\r\nDELE wichtig", "STOR x\nDELE y", "STOR x\ry", "RETR a\0b"] {
            assert!(matches!(check_line(bad), Err(RemoteError::Other(_))), "{bad:?}");
        }
    }

    /// Mini-FTP-Server für einen Download: liefert 30 Bytes langsam aus (10 x 60 ms) und
    /// beantwortet NOOP sofort (`late` = false) oder erst nach dem 226 (`late` = true).
    /// Gibt Port und die Zahl der gesehenen NOOPs zurück.
    fn mock_ftp(late: bool) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{BufRead, BufReader};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let seen = Arc::new(AtomicUsize::new(0));
        let seen2 = seen.clone();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut rd = BufReader::new(c.try_clone().unwrap());
            c.write_all(b"220 hi\r\n").unwrap();
            let mut data_l: Option<TcpListener> = None;
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let mut queued = 0;
            let mut busy = false;
            loop {
                if busy && rx.try_recv().is_ok() {
                    busy = false;
                    c.write_all(b"226 done\r\n").unwrap();
                    for _ in 0..queued {
                        c.write_all(b"200 NOOP ok\r\n").unwrap();
                    }
                    queued = 0;
                }
                rd.get_ref().set_read_timeout(Some(Duration::from_millis(20))).unwrap();
                let mut line = String::new();
                match rd.read_line(&mut line) {
                    Ok(0) => return,
                    Ok(_) => {}
                    Err(_) => continue,
                }
                let verb = line.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
                let reply: String = match verb.as_str() {
                    "USER" => "331 pass\r\n".into(),
                    "PASS" => "230 ok\r\n".into(),
                    "PWD" => "257 \"/\"\r\n".into(),
                    "TYPE" => "200 ok\r\n".into(),
                    "PASV" => {
                        let d = TcpListener::bind("127.0.0.1:0").unwrap();
                        let p = d.local_addr().unwrap().port();
                        data_l = Some(d);
                        format!("227 ok (127,0,0,1,{},{})\r\n", p >> 8, p & 0xff)
                    }
                    "RETR" => {
                        let d = data_l.take().unwrap();
                        let tx = tx.clone();
                        busy = true;
                        std::thread::spawn(move || {
                            let (mut s, _) = d.accept().unwrap();
                            for _ in 0..10 {
                                s.write_all(b"abc").unwrap();
                                std::thread::sleep(Duration::from_millis(60));
                            }
                            drop(s);
                            let _ = tx.send(());
                        });
                        "150 here\r\n".into()
                    }
                    "NOOP" => {
                        seen2.fetch_add(1, Ordering::SeqCst);
                        if late {
                            queued += 1;
                            String::new()
                        } else {
                            "200 NOOP ok\r\n".into()
                        }
                    }
                    _ => "502 no\r\n".into(),
                };
                c.write_all(reply.as_bytes()).unwrap();
            }
        });
        (port, seen)
    }

    fn noop_download(late: bool) {
        let (port, seen) = mock_ftp(late);
        let o = FtpOptions {
            tw: Tweaks {
                no_feat: true,
                noop_xfer: Some(Duration::from_millis(100)),
                // Socket-Optionen auf Steuer- und Datenverbindung dürfen nichts stören
                sock: crate::net::SockOpts { keepalive: Some(Duration::from_secs(60)), send_buf: Some(64 * 1024), recv_buf: Some(768 * 1024), qos: true },
                ..Tweaks::default()
            },
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            pass: "p".into(),
            tls: TlsMode::None,
            passive: true,
            timeout: Duration::from_secs(5),
            trusted: Vec::new(),
        };
        let log: Logger = Arc::new(|_, _| {});
        let mut ftp = Ftp::connect(&o, log, Arc::new(Mutex::new(None))).unwrap();
        let dir = std::env::temp_dir().join(format!("transfer-noop-{late}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("f.bin");
        ftp.download("/f.bin", &local, false, 0, 0, &Abort::default(), &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(&local).unwrap().len(), 30);
        assert!(seen.load(std::sync::atomic::Ordering::SeqCst) >= 2, "NOOPs während der Übertragung");
        // Keine verirrte 200 beim nächsten Befehl
        assert_eq!(ftp.cmd("PWD").unwrap().code, 257);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn noop_during_transfer_answered_at_once() {
        noop_download(false);
    }

    #[test]
    fn noop_during_transfer_answered_after_226() {
        noop_download(true);
    }

    /// Mit TLS 1.3 schickt der Server auf der Datenverbindung noch Sitzungstickets, die beim Upload
    /// niemand liest. Schließt der Client sie davor, verwirft TCP, was der Server noch nicht gelesen
    /// hat (426, vsftpd), und die Datei ist gekürzt.
    #[test]
    fn upload_survives_unread_bytes_from_the_server() {
        use std::io::{BufRead, BufReader};
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut rd = BufReader::new(c.try_clone().unwrap());
            c.write_all(b"220 hi\r\n").unwrap();
            let mut data_l: Option<TcpListener> = None;
            let mut line = String::new();
            while rd.read_line(&mut line).unwrap_or(0) > 0 {
                let verb = line.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
                line.clear();
                let reply: String = match verb.as_str() {
                    "USER" => "331 pass\r\n".into(),
                    "PASS" => "230 ok\r\n".into(),
                    "PWD" => "257 \"/\"\r\n".into(),
                    "TYPE" => "200 ok\r\n".into(),
                    "PASV" => {
                        let d = TcpListener::bind("127.0.0.1:0").unwrap();
                        let p = d.local_addr().unwrap().port();
                        data_l = Some(d);
                        format!("227 ok (127,0,0,1,{},{})\r\n", p >> 8, p & 0xff)
                    }
                    "STOR" => {
                        c.write_all(b"150 here\r\n").unwrap();
                        let (mut s, _) = data_l.take().unwrap().accept().unwrap();
                        s.write_all(b"ticket").unwrap();
                        std::thread::sleep(Duration::from_millis(300));
                        let mut got = Vec::new();
                        match s.read_to_end(&mut got) {
                            Ok(200_000) => "226 done\r\n".into(),
                            r => format!("426 {r:?} {}\r\n", got.len()),
                        }
                    }
                    _ => "502 no\r\n".into(),
                };
                c.write_all(reply.as_bytes()).unwrap();
            }
        });
        let o = FtpOptions {
            tw: Tweaks { no_feat: true, ..Tweaks::default() },
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            pass: "p".into(),
            tls: TlsMode::None,
            passive: true,
            timeout: Duration::from_secs(5),
            trusted: Vec::new(),
        };
        let mut ftp = Ftp::connect(&o, Arc::new(|_, _| {}), Arc::new(Mutex::new(None))).unwrap();
        let local = std::env::temp_dir().join(format!("transfer-ticket-{}", std::process::id()));
        std::fs::write(&local, vec![7u8; 200_000]).unwrap();
        let r = ftp.upload(&local, "/f.bin", false, 0, 0, &Abort::default(), &mut |_| {});
        let _ = std::fs::remove_file(&local);
        assert!(r.is_ok(), "{:?}", r.err().map(|e| e.to_string()));
    }

    /// Wegwerf-Zertifikat samt Schlüssel, nur für den Testserver auf 127.0.0.1.
    const TEST_CERT: &str = "MIIBkDCCATagAwIBAgIUXMQZ4seH+5aJlfeO4e61/V5O9QYwCgYIKoZIzj0EAwIwFDESMBAGA1UEAwwJbG9jYWxob3N0MCAXDTI2MTIyMjEzMzIwNFoYDzIxMjYxMTI4MTMzMjA0WjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAQp2jyDrgEjAk/Lmz8mI6czKbis1xd47F0Touz9meHj6vX6wqxog+YH4Z6BN8Pg3vf3fTB3W+qJFVkGJR207+Aio2QwYjAdBgNVHQ4EFgQUFUk0PHKdbScgyGlWwO0aAQQHvGkwHwYDVR0jBBgwFoAUFUk0PHKdbScgyGlWwO0aAQQHvGkwDwYDVR0TAQH/BAUwAwEB/zAPBgNVHREECDAGhwR/AAABMAoGCCqGSM49BAMCA0gAMEUCIQDIOl7DBcSR5xISDFu16fzGCg9AVdEbG2xbgzMD5BTgcwIgVw/2/wcYWnFcZZ11g/jA/n7YBExjge9r+J73+net0tg=";
    const TEST_KEY: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg8LnWKX4sneR/lZGy0S3R+wagje6kpysCbEED3SGvbVuhRANCAAQp2jyDrgEjAk/Lmz8mI6czKbis1xd47F0Touz9meHj6vX6wqxog+YH4Z6BN8Pg3vf3fTB3W+qJFVkGJR207+Ai";

    /// Wie vsftpd mit `require_ssl_reuse`: jede Datenverbindung muss die Sitzung übernehmen, und mit
    /// TLS 1.3 gilt ein Ticket nur einmal. Der Vorrat aus der Steuerverbindung reicht für zwei.
    #[test]
    fn every_upload_can_resume_the_tls_session() {
        use base64::Engine;
        use rustls::{HandshakeKind, ServerConfig, ServerConnection};
        use std::io::{BufRead, BufReader};
        let der = |s: &str| base64::engine::general_purpose::STANDARD.decode(s).unwrap();
        let cert = der(TEST_CERT);
        let cfg = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone().into()], rustls::pki_types::PrivatePkcs8KeyDer::from(der(TEST_KEY)).into())
            .unwrap();
        let cfg = Arc::new(cfg);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let tls = |l: &TcpListener| StreamOwned::new(ServerConnection::new(cfg.clone()).unwrap(), l.accept().unwrap().0);
            let mut c = BufReader::new(tls(&l));
            c.get_mut().write_all(b"220 hi\r\n").unwrap();
            let mut data_l: Option<TcpListener> = None;
            let mut line = String::new();
            while c.read_line(&mut line).unwrap_or(0) > 0 {
                let verb = line.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
                line.clear();
                let reply: String = match verb.as_str() {
                    "USER" => "331 pass".into(),
                    "PASS" => "230 ok".into(),
                    "PWD" => "257 \"/\"".into(),
                    "TYPE" | "PBSZ" | "PROT" => "200 ok".into(),
                    "PASV" => {
                        let d = TcpListener::bind("127.0.0.1:0").unwrap();
                        let p = d.local_addr().unwrap().port();
                        data_l = Some(d);
                        format!("227 ok (127,0,0,1,{},{})", p >> 8, p & 0xff)
                    }
                    "STOR" => {
                        c.get_mut().write_all(b"150 here\r\n").unwrap();
                        let mut s = tls(&data_l.take().unwrap());
                        let got = s.read_to_end(&mut Vec::new());
                        match (got, s.conn.handshake_kind()) {
                            (Ok(5), Some(HandshakeKind::Resumed)) => "226 done".into(),
                            (Ok(5), k) => format!("522 session reuse required ({k:?})"),
                            (r, _) => format!("426 {r:?}"),
                        }
                    }
                    _ => "502 no".into(),
                };
                c.get_mut().write_all(format!("{reply}\r\n").as_bytes()).unwrap();
            }
        });
        let o = FtpOptions {
            tw: Tweaks { no_feat: true, ..Tweaks::default() },
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            pass: "p".into(),
            tls: TlsMode::Implicit,
            passive: true,
            timeout: Duration::from_secs(5),
            trusted: vec![fingerprint(&cert)],
        };
        let mut ftp = Ftp::connect(&o, Arc::new(|_, _| {}), Arc::new(Mutex::new(None))).unwrap();
        let local = std::env::temp_dir().join(format!("transfer-resume-{}", std::process::id()));
        std::fs::write(&local, b"hallo").unwrap();
        for n in 1..=6 {
            let r = ftp.upload(&local, "/f.txt", false, 0, 0, &Abort::default(), &mut |_| {});
            assert!(r.is_ok(), "Upload {n}: {:?}", r.err().map(|e| e.to_string()));
        }
        let _ = std::fs::remove_file(&local);
    }

    /// Mini-Server mit MODE Z: RETR liefert `payload`, STOR nimmt Daten an; beides
    /// komprimiert, solange MODE Z gilt. Gibt Port, Befehle und den hochgeladenen Inhalt zurück.
    #[allow(clippy::type_complexity)]
    fn mock_modez(payload: &'static [u8]) -> (u16, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<u8>>>) {
        use std::io::{BufRead, BufReader};
        let cmds = Arc::new(Mutex::new(Vec::new()));
        let stored = Arc::new(Mutex::new(Vec::new()));
        let (c2, s2) = (cmds.clone(), stored.clone());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut rd = BufReader::new(c.try_clone().unwrap());
            c.write_all(b"220 hi\r\n").unwrap();
            let mut z = false;
            let mut data_l: Option<TcpListener> = None;
            let mut line = String::new();
            while rd.read_line(&mut line).unwrap_or(0) > 0 {
                let cmd = line.trim().to_string();
                line.clear();
                c2.lock().unwrap().push(cmd.clone());
                let verb = cmd.split(' ').next().unwrap_or("").to_ascii_uppercase();
                let reply: String = match verb.as_str() {
                    "USER" => "331 pass".into(),
                    "PASS" => "230 ok".into(),
                    "PWD" => "257 \"/\"".into(),
                    "FEAT" => "211-Features:\r\n MODE Z\r\n211 End".into(),
                    "MODE" => {
                        z = cmd.ends_with('Z');
                        "200 ok".into()
                    }
                    "PASV" => {
                        let d = TcpListener::bind("127.0.0.1:0").unwrap();
                        let p = d.local_addr().unwrap().port();
                        data_l = Some(d);
                        format!("227 ok (127,0,0,1,{},{})", p >> 8, p & 0xff)
                    }
                    "RETR" | "STOR" | "LIST" => {
                        c.write_all(b"150 here\r\n").unwrap();
                        let (mut s, _) = data_l.take().unwrap().accept().unwrap();
                        if verb == "RETR" || verb == "LIST" {
                            let body: &[u8] = if verb == "LIST" { b"-rw-r--r--    1 ftp      ftp            10 Jan 05  2023 liste.txt\r\n" } else { payload };
                            let bytes = if z {
                                let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                                e.write_all(body).unwrap();
                                e.finish().unwrap()
                            } else {
                                body.to_vec()
                            };
                            s.write_all(&bytes).unwrap();
                        } else {
                            let mut got = Vec::new();
                            s.read_to_end(&mut got).unwrap();
                            if z {
                                let mut out = Vec::new();
                                flate2::read::ZlibDecoder::new(&got[..]).read_to_end(&mut out).unwrap();
                                got = out;
                            }
                            *s2.lock().unwrap() = got;
                        }
                        drop(s);
                        "226 done".into()
                    }
                    _ => "200 ok".into(),
                };
                c.write_all(format!("{reply}\r\n").as_bytes()).unwrap();
            }
        });
        (port, cmds, stored)
    }

    fn modez_ftp(port: u16, z: bool) -> Ftp {
        let o = FtpOptions {
            tw: Tweaks { z_down: z, z_up: z, z_list: z, ..Tweaks::default() },
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            pass: "p".into(),
            tls: TlsMode::None,
            passive: true,
            timeout: Duration::from_secs(5),
            trusted: Vec::new(),
        };
        Ftp::connect(&o, Arc::new(|_, _| {}), Arc::new(Mutex::new(None))).unwrap()
    }

    #[test]
    fn mode_z_download_and_upload() {
        const BODY: &[u8] = b"komprimierbar komprimierbar komprimierbar komprimierbar\n";
        let (port, cmds, stored) = mock_modez(BODY);
        let mut ftp = modez_ftp(port, true);
        let dir = std::env::temp_dir().join(format!("transfer-modez-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("a.txt");
        ftp.download("/a.txt", &local, false, 0, 0, &Abort::default(), &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), BODY);
        ftp.upload(&local, "/b.txt", false, 0, 0, &Abort::default(), &mut |_| {}).unwrap();
        assert_eq!(*stored.lock().unwrap(), BODY);
        assert!(cmds.lock().unwrap().iter().any(|c| c == "MODE Z"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// SOCKS5 ohne Anmeldung, leitet jede Verbindung zum gewünschten Ziel weiter und zählt sie.
    fn socks5_relay() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c2 = count.clone();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::spawn(move || {
                    let mut b = [0u8; 3];
                    s.read_exact(&mut b).unwrap();
                    s.write_all(&[5, 0]).unwrap();
                    let mut h = [0u8; 4];
                    s.read_exact(&mut h).unwrap();
                    let host = match h[3] {
                        1 => {
                            let mut a = [0u8; 4];
                            s.read_exact(&mut a).unwrap();
                            std::net::Ipv4Addr::from(a).to_string()
                        }
                        _ => {
                            let mut n = [0u8; 1];
                            s.read_exact(&mut n).unwrap();
                            let mut name = vec![0u8; n[0] as usize];
                            s.read_exact(&mut name).unwrap();
                            String::from_utf8(name).unwrap()
                        }
                    };
                    let mut p = [0u8; 2];
                    s.read_exact(&mut p).unwrap();
                    let up = TcpStream::connect((host.as_str(), u16::from_be_bytes(p))).unwrap();
                    s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
                    let (mut a, mut b2) = (s.try_clone().unwrap(), up.try_clone().unwrap());
                    let (mut up2, mut s2) = (up, s);
                    std::thread::spawn(move || {
                        let _ = io::copy(&mut a, &mut up2);
                        let _ = up2.shutdown(Shutdown::Write);
                    });
                    let _ = io::copy(&mut b2, &mut s2);
                    let _ = s2.shutdown(Shutdown::Write);
                });
            }
        });
        (port, count)
    }

    #[test]
    fn ftp_through_socks5_proxy() {
        const BODY: &[u8] = b"durch den proxy\n";
        let (port, _, _) = mock_modez(BODY);
        let (pport, count) = socks5_relay();
        let o = FtpOptions {
            tw: Tweaks { proxy: Some(crate::proxy::Proxy { name: "p".into(), host: "127.0.0.1".into(), port: pport, ..Default::default() }), ..Tweaks::default() },
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            pass: "p".into(),
            tls: TlsMode::None,
            passive: false,
            timeout: Duration::from_secs(5),
            trusted: Vec::new(),
        };
        let mut ftp = Ftp::connect(&o, Arc::new(|_, _| {}), Arc::new(Mutex::new(None))).unwrap();
        assert_eq!(ftp.list().unwrap().len(), 1);
        let dir = std::env::temp_dir().join(format!("transfer-proxy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("a.txt");
        ftp.download("/a.txt", &local, false, 0, 0, &Abort::default(), &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), BODY);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 3, "Steuerung, Liste und Download über den Proxy, trotz 'aktiv'");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn mode_z_listing_follows_its_own_setting() {
        const BODY: &[u8] = b"x\n";
        let (port, cmds, _) = mock_modez(BODY);
        let mut ftp = modez_ftp(port, true);
        // Liste mit MODE Z, auch ohne vorherigen Download
        let names: Vec<String> = ftp.list().unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["liste.txt"]);
        assert!(cmds.lock().unwrap().iter().any(|c| c == "MODE Z"));
        // Liste ohne MODE Z, nachdem es eingeschaltet war
        ftp.tw.z_list = false;
        let names: Vec<String> = ftp.list().unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["liste.txt"]);
        assert_eq!(cmds.lock().unwrap().iter().filter(|c| c.starts_with("MODE")).last().unwrap(), "MODE S");
    }

    #[test]
    fn mode_z_off_stays_stream() {
        const BODY: &[u8] = b"klartext\n";
        let (port, cmds, _) = mock_modez(BODY);
        let mut ftp = modez_ftp(port, false);
        let dir = std::env::temp_dir().join(format!("transfer-modes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("a.txt");
        ftp.download("/a.txt", &local, false, 0, 0, &Abort::default(), &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), BODY);
        assert!(!cmds.lock().unwrap().iter().any(|c| c.starts_with("MODE")), "ohne Wunsch kein MODE");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cipher_list_accepts_openssl_and_rustls_names() {
        let all = rustls::crypto::ring::default_provider().cipher_suites;
        let names = |v: Vec<rustls::SupportedCipherSuite>| v.iter().map(|s| format!("{:?}", s.suite())).collect::<Vec<_>>();
        assert_eq!(names(pick_suites(&all, "ECDHE-RSA-AES256-GCM-SHA384:TLS_AES_256_GCM_SHA384")), ["TLS13_AES_256_GCM_SHA384", "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384"]);
        assert_eq!(names(pick_suites(&all, "TLS13_CHACHA20_POLY1305_SHA256, !RC4 HIGH")), ["TLS13_CHACHA20_POLY1305_SHA256"], "Unbekanntes wird ignoriert");
        assert_eq!(pick_suites(&all, "").len(), all.len(), "leer: alle");
        assert_eq!(pick_suites(&all, "RC4-MD5:ALL").len(), all.len(), "nichts passt: alle");
    }

    #[test]
    fn auto_sends_like_the_server_speaks() {
        use crate::charset::Charset;
        assert_eq!(send_charset(Charset::Auto, false, false), Charset::Auto, "nichts Altes gesehen: UTF-8");
        assert_eq!(send_charset(Charset::Auto, true, false), Charset::Win1252, "Server liefert 8-Bit");
        assert_eq!(send_charset(Charset::Auto, true, true), Charset::Auto, "FEAT nennt UTF8");
        assert_eq!(send_charset(Charset::Cp850, false, true), Charset::Cp850, "fest gewählt");
    }

    #[test]
    fn resume_follows_site_setting() {
        // Seite > FTP > Fortsetzen: 0 automatisch, 1 REST STREAM, 2 aus
        assert!(resume_allowed(0, true, true), "FEAT nennt REST");
        assert!(!resume_allowed(0, false, true), "FEAT ohne REST");
        assert!(resume_allowed(0, false, false), "kein FEAT: versuchen");
        assert!(resume_allowed(1, false, true), "erzwungen");
        assert!(!resume_allowed(2, true, true), "aus");
    }

    #[test]
    fn unix_list() {
        let e = parse_list("drwxr-xr-x    2 ftp      ftp          4096 Jan 05  2023 public html").unwrap();
        assert!(e.is_dir);
        assert_eq!(e.name, "public html");
        let f = parse_list("-rw-r--r--    1 1000     1000      1234567 Mar  3 12:01 file.zip").unwrap();
        assert_eq!(f.size, 1234567);
        assert_eq!(f.owner, "1000");
        let l = parse_list("lrwxrwxrwx 1 root root 7 Jan 1 2020 www -> htdocs").unwrap();
        assert_eq!(l.name, "www");
        assert!(l.is_link);
    }

    #[test]
    fn dos_list() {
        let e = parse_list("01-31-24  10:15AM       <DIR>          My Folder").unwrap();
        assert!(e.is_dir);
        assert_eq!(e.name, "My Folder");
        let f = parse_list("12-01-23  03:00PM                 2048 a.txt").unwrap();
        assert_eq!(f.size, 2048);
    }

    #[test]
    fn mlsd() {
        let e = parse_mlsd("type=file;size=10;modify=20240101120000;UNIX.mode=0644; a b.txt").unwrap();
        assert_eq!(e.name, "a b.txt");
        assert_eq!(e.size, 10);
        assert_eq!(e.attrib, "-rw-r--r--");
        assert!(parse_mlsd("type=cdir;modify=20240101120000; .").is_none());
    }

    #[test]
    fn pasv_epsv() {
        assert_eq!(parse_epsv("229 Entering Extended Passive Mode (|||50123|)"), Some(50123));
        let (ip, port) = parse_pasv("227 Entering Passive Mode (192,168,1,2,195,80).").unwrap();
        assert_eq!(ip.to_string(), "192.168.1.2");
        assert_eq!(port, 195 * 256 + 80);
    }
}
