//! SFTP over SSH with russh (pure Rust: curve25519, ed25519, chacha20-poly1305, aes-gcm, rsa-sha2).
//! The session thread owns a small tokio runtime and blocks on each call.

use crate::files::{mode_string, FileEntry};
use crate::ftp::Throttle;
use crate::remote::{Abort, LogKind, Logger, RemoteError, TrustRequest};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use crate::sshkeys::known_hosts::{self, HostKey, Verdict};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// Antwort des Servers oder Ende der Verbindung? Das Ende meldet russh-sftp nur als Text. Erst als
/// `Closed` gilt die Sitzung als abgerissen, sonst sähe sie weiter verbunden aus.
fn failed(e: russh_sftp::client::error::Error) -> RemoteError {
    use russh_sftp::client::error::Error;
    match e {
        Error::IO(_) => RemoteError::Closed,
        Error::UnexpectedBehavior(t) if ["sender dropped", "session closed", "SendError", "RecvError"].iter().any(|s| t.starts_with(s)) => RemoteError::Closed,
        e => RemoteError::Server(e.to_string()),
    }
}

pub struct SftpOptions {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pass: String,
    pub key_file: String,
    pub key_pass: String,
    pub timeout: Duration,
    pub trust: crate::remote::SshTrust,
    /// Lokale Adresse (Socket an IP binden), sonst wählt Windows.
    pub bind: Option<std::net::IpAddr>,
    /// Keepalive, Puffer und QoS (Einstellungen > Verbindung).
    pub sock: crate::net::SockOpts,
    /// Verfahren und Kompression.
    pub algos: crate::algos::Algos,
    /// Kompression bei Servern im lokalen Netz abschalten.
    pub compress_not_lan: bool,
    pub proxy: Option<crate::proxy::Proxy>,
    /// Schlüsseldateien, die ohne Angabe probiert werden (wie ssh: `id_ed25519` und andere aus dem
    /// Profil). Nur unverschlüsselte, eine Rückfrage nach der Passphrase gibt es hier nicht.
    pub default_keys: Vec<std::path::PathBuf>,
}

struct Handler {
    host: String,
    port: u16,
    trust: crate::remote::SshTrust,
    rejected: Arc<Mutex<Option<TrustRequest>>>,
    log: Logger,
}

/// Schlüsselaustausch in der Reihenfolge von OpenSSH, group-exchange erst zuletzt: ProFTPD
/// mod_sftp (z.B. Hetzner Storage Box) scheitert damit an russhs Gruppengröße, und russh
/// würde es ohne ecdh-nistp sonst als Erstes wählen.
const KEX_ORDER: &[russh::kex::Name] = &[
    russh::kex::MLKEM768X25519_SHA256,
    russh::kex::CURVE25519,
    russh::kex::CURVE25519_PRE_RFC_8731,
    russh::kex::ECDH_SHA2_NISTP256,
    russh::kex::ECDH_SHA2_NISTP384,
    russh::kex::ECDH_SHA2_NISTP521,
    russh::kex::DH_G16_SHA512,
    russh::kex::DH_G18_SHA512,
    russh::kex::DH_G17_SHA512,
    russh::kex::DH_G15_SHA512,
    russh::kex::DH_G14_SHA256,
    russh::kex::DH_GEX_SHA256,
    russh::kex::EXTENSION_SUPPORT_AS_CLIENT,
    russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
];

/// Verbindungseinstellungen für russh aus den gewählten Verfahren. Unbekannte Namen fallen
/// weg; Erweiterungen (ext-info, strict-kex) sind immer dabei.
pub fn client_config(a: &crate::algos::Algos) -> russh::client::Config {
    use std::borrow::Cow;
    let mut kex: Vec<russh::kex::Name> = a.kex.iter().filter_map(|n| russh::kex::Name::try_from(n.as_str()).ok()).collect();
    if kex.is_empty() {
        kex = KEX_ORDER.to_vec();
    }
    for e in [russh::kex::EXTENSION_SUPPORT_AS_CLIENT, russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT] {
        if !kex.contains(&e) {
            kex.push(e);
        }
    }
    let mut preferred = russh::Preferred { kex: Cow::Owned(kex), ..Default::default() };
    let cipher: Vec<russh::cipher::Name> = a.cipher.iter().filter_map(|n| russh::cipher::Name::try_from(n.as_str()).ok()).collect();
    if !cipher.is_empty() {
        preferred.cipher = Cow::Owned(cipher);
    }
    let mac: Vec<russh::mac::Name> = a.mac.iter().filter_map(|n| russh::mac::Name::try_from(n.as_str()).ok()).collect();
    if !mac.is_empty() {
        preferred.mac = Cow::Owned(mac);
    }
    preferred.compression = if a.compress {
        Cow::Owned(vec![russh::compression::ZLIB_LEGACY, russh::compression::ZLIB, russh::compression::NONE])
    } else {
        Cow::Owned(vec![russh::compression::NONE])
    };
    russh::client::Config {
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(30)),
        preferred,
        ..Default::default()
    }
}

#[derive(Debug, PartialEq)]
enum Judgement {
    Accept,
    /// Alter Fingerabdruck: gilt, der ganze Schlüssel kommt nach `known_hosts`
    Learn,
    Ask,
    Refuse,
}

/// Darf mit diesem Hostschlüssel verbunden werden? Kennt `known_hosts` den Host mit einem anderen
/// Schlüssel, zählt ein alter Fingerabdruck nicht mehr.
fn judge(known: &str, trust: &crate::remote::SshTrust, seen: &HostKey) -> Judgement {
    match known_hosts::check(known, seen) {
        Verdict::Known => Judgement::Accept,
        Verdict::Revoked => Judgement::Refuse,
        _ if trust.once.contains(&seen.sha256) => Judgement::Accept,
        Verdict::Unknown if trust.old.contains(&seen.sha256) => Judgement::Learn,
        _ => Judgement::Ask,
    }
}

impl russh::client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let pk = key.public_key();
        let fp = pk.fingerprint(HashAlg::Sha256).to_string();
        (self.log)(LogKind::Info, format!("{} {}", pk.algorithm().as_str(), fp));
        let seen = HostKey::new(&self.host, self.port, &pk);
        // Nicht lesbar zählt wie leer: dann wird gefragt, nie still vertraut
        let known = known_hosts::read(&crate::sshkeys::files::WinFs, &self.trust.known).unwrap_or_else(|e| {
            (self.log)(LogKind::Error, e);
            String::new()
        });
        match judge(&known, &self.trust, &seen) {
            Judgement::Accept => return Ok(true),
            Judgement::Learn => {
                self.trust.learned.lock().unwrap().push(seen);
                return Ok(true);
            }
            Judgement::Refuse => {
                (self.log)(LogKind::Error, crate::i18n::tr("This host key is marked as revoked in known_hosts."));
                return Ok(false);
            }
            Judgement::Ask => {}
        }
        *self.rejected.lock().unwrap() = Some(TrustRequest {
            host: self.host.clone(),
            fingerprint: fp,
            reason: pk.algorithm().as_str().to_string(),
            host_key: Some(seen),
        });
        Ok(false)
    }
}

pub struct Sftp {
    rt: tokio::runtime::Runtime,
    handle: russh::client::Handle<Handler>,
    sftp: SftpSession,
    /// Zweiter SFTP-Kanal nur für Ordnerlisten: SftpSession verwirft die Langform (`ls -l`), und
    /// nur dort stehen bei SFTP 3 die Namen von Besitzer und Gruppe. None: Server erlaubt keinen
    /// zweiten Kanal, dann bleiben es Zahlen.
    names: Option<russh_sftp::client::RawSftpSession>,
    pub cwd: String,
    log: Logger,
}

fn err<E: std::fmt::Display>(e: E) -> RemoteError {
    RemoteError::Other(e.to_string())
}

/// Welche Passphrasen für die Schlüsseldatei versucht werden, in dieser Reihenfolge.
/// Ohne eigene Passphrase erst unverschlüsselt, dann das Passwort (so hielten es ältere
/// Versionen, die Seiten sollen weiter funktionieren).
pub fn passphrase_candidates(key_pass: &str, pass: &str) -> Vec<Option<String>> {
    if !key_pass.is_empty() {
        vec![Some(key_pass.to_string())]
    } else if !pass.is_empty() {
        vec![None, Some(pass.to_string())]
    } else {
        vec![None]
    }
}

/// Womit die Anmeldung geklappt hat (für die Logzeile danach).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AuthVia {
    Key,
    Pageant,
    Agent,
    DefaultKey,
    Password,
}

/// Englischer Fehlertext, wenn die Schlüsseldatei nicht geladen werden konnte.
pub fn key_error_text(e: &russh::keys::Error, tried_passphrase: bool) -> &'static str {
    use russh::keys::Error as E;
    match e {
        E::KeyIsEncrypted if !tried_passphrase => "Passphrase required",
        E::KeyIsEncrypted | E::SshKey(_) | E::Unpad(_) | E::Pad(_) if tried_passphrase => "Wrong passphrase",
        _ => "Key file could not be read",
    }
}

/// Pageant nur fragen, wenn weder Schlüsseldatei noch Passwort eingetragen sind. Mit
/// Passwort würden viele Pageant-Schlüssel sonst die Versuche des Servers (MaxAuthTries)
/// aufbrauchen, bevor das Passwort drankommt.
pub fn use_pageant(key_file: &str, pass: &str) -> bool {
    key_file.is_empty() && pass.is_empty()
}

/// Englischer Text für tr().
pub fn auth_message(v: AuthVia) -> &'static str {
    match v {
        AuthVia::Password => "Keyboard Authentication, Password Sent.",
        AuthVia::Key => "Public key accepted.",
        AuthVia::Pageant => "Public key accepted (Pageant).",
        AuthVia::Agent => "Public key accepted (SSH agent).",
        AuthVia::DefaultKey => "Public key accepted (default key).",
    }
}

pub fn join(dir: &str, name: &str) -> String {
    if name.starts_with('/') {
        name.to_string()
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

pub fn parent(path: &str) -> String {
    let t = path.trim_end_matches('/');
    match t.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => t[..i].to_string(),
    }
}

/// Alle Schlüssel eines Agenten probieren.
#[cfg(windows)]
async fn try_agent<S>(handle: &mut russh::client::Handle<Handler>, user: &str, agent: &mut russh::keys::agent::client::AgentClient<S>) -> bool
where
    S: russh::keys::agent::client::AgentStream + Send + Unpin + 'static,
{
    let Ok(ids) = agent.request_identities().await else { return false };
    for id in ids {
        let pk = id.public_key().into_owned();
        let hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
        if handle.authenticate_publickey_with(user, pk, hash, agent).await.is_ok_and(|r| r.success()) {
            return true;
        }
    }
    false
}

impl Sftp {
    pub fn connect(
        o: &SftpOptions,
        log: Logger,
        rejected: Arc<Mutex<Option<TrustRequest>>>,
    ) -> Result<Sftp, RemoteError> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(err)?;
        log(LogKind::Info, crate::i18n::trf("Connecting to %s (ip = %s) Port: %s", &[&o.host, &o.host, &o.port.to_string()]));
        let handler = Handler {
            host: o.host.clone(),
            port: o.port,
            trust: o.trust.clone(),
            rejected: rejected.clone(),
            log: log.clone(),
        };
        // Die TCP-Verbindung baut der Kern selbst auf, damit Bindung und Socket-Optionen greifen
        let tcp = match &o.proxy {
            Some(p) => {
                log(LogKind::Info, format!("{} {} ({}:{})", p.kind.label(), p.name, p.host, p.port));
                crate::proxy::connect(p, &o.host, o.port, o.bind, o.timeout).map_err(err)?
            }
            None => crate::net::connect_host(&o.host, o.port, o.bind, o.timeout).map_err(err)?,
        };
        crate::net::apply(&tcp, &o.sock);
        let mut algos = o.algos.clone();
        if algos.compress && o.compress_not_lan && tcp.peer_addr().is_ok_and(|a| crate::net::is_lan(&a.ip())) {
            algos.compress = false;
        }
        let config = Arc::new(client_config(&algos));
        tcp.set_nonblocking(true).map_err(err)?;
        let mut handle = rt
            .block_on(async {
                let fut = async { russh::client::connect_stream(config, tokio::net::TcpStream::from_std(tcp)?, handler).await };
                tokio::time::timeout(o.timeout, fut).await
            })
            .map_err(|_| RemoteError::Other("connection timeout".into()))?
            .map_err(|e| {
                if rejected.lock().unwrap().is_some() {
                    RemoteError::Untrusted(e.to_string())
                } else {
                    err(e)
                }
            })?;
        log(LogKind::Info, crate::i18n::tr("Connected"));
        let log2 = log.clone();
        let authed = rt.block_on(async {
            // 1. Schlüsseldatei (eigene Passphrase, sonst unverschlüsselt, sonst Passwort).
            if !o.key_file.is_empty() {
                if std::fs::metadata(&o.key_file).is_err() {
                    return Err(RemoteError::Login(format!("{}: {}", crate::i18n::tr("Key file could not be read"), o.key_file)));
                }
                let candidates = passphrase_candidates(&o.key_pass, &o.pass);
                let tried_passphrase = candidates.iter().any(Option::is_some);
                let mut key = None;
                let mut last = None;
                for cand in candidates {
                    match russh::keys::load_secret_key(&o.key_file, cand.as_deref()) {
                        Ok(k) => {
                            key = Some(k);
                            break;
                        }
                        Err(e) => last = Some(e),
                    }
                }
                let Some(key) = key else {
                    let text = last.as_ref().map(|e| key_error_text(e, tried_passphrase)).unwrap_or("Key file could not be read");
                    let msg = match (&last, text) {
                        (Some(e), "Key file could not be read") => format!("{}: {e}", crate::i18n::tr(text)),
                        _ => crate::i18n::tr(text),
                    };
                    return Err(RemoteError::Login(format!("{msg} ({})", o.key_file)));
                };
                let hash = handle.best_supported_rsa_hash().await.map_err(err)?.flatten();
                let r = handle
                    .authenticate_publickey(&o.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                    .await
                    .map_err(err)?;
                match r {
                    russh::client::AuthResult::Success => return Ok::<Option<AuthVia>, RemoteError>(Some(AuthVia::Key)),
                    russh::client::AuthResult::Failure { partial_success: true, .. } => {
                        (log2)(LogKind::Info, crate::i18n::tr("Key accepted, the server also wants the password."));
                    }
                    russh::client::AuthResult::Failure { .. } => {
                        (log2)(LogKind::Error, crate::i18n::tr("Server rejected the key"));
                    }
                }
            } else if use_pageant(&o.key_file, &o.pass) {
                // 2. Pageant und der SSH-Agent von Windows, wenn sie laufen (leise, wenn nicht).
                #[cfg(windows)]
                {
                    if let Ok(mut agent) = russh::keys::agent::client::AgentClient::connect_pageant().await {
                        if try_agent(&mut handle, &o.user, &mut agent).await {
                            return Ok(Some(AuthVia::Pageant));
                        }
                    }
                    if let Ok(mut agent) = russh::keys::agent::client::AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
                        if try_agent(&mut handle, &o.user, &mut agent).await {
                            return Ok(Some(AuthVia::Agent));
                        }
                    }
                }
                for path in &o.default_keys {
                    let Ok(key) = russh::keys::load_secret_key(path, None) else { continue };
                    let hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
                    let r = handle.authenticate_publickey(&o.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await.map_err(err)?;
                    if r.success() {
                        return Ok(Some(AuthVia::DefaultKey));
                    }
                }
            }
            // 3. Passwort, 4. Keyboard-Interactive.
            if o.pass.is_empty() && !o.key_file.is_empty() {
                return Ok(None);
            }
            let r = handle.authenticate_password(&o.user, &o.pass).await.map_err(err)?;
            if r.success() {
                return Ok(Some(AuthVia::Password));
            }
            // Many servers only offer keyboard-interactive; answer every prompt with the password.
            let mut resp = handle
                .authenticate_keyboard_interactive_start(&o.user, None::<String>)
                .await
                .map_err(err)?;
            for _ in 0..5 {
                match resp {
                    russh::client::KeyboardInteractiveAuthResponse::Success => return Ok(Some(AuthVia::Password)),
                    russh::client::KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(None),
                    russh::client::KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                        let answers = prompts.iter().map(|_| o.pass.clone()).collect();
                        resp = handle
                            .authenticate_keyboard_interactive_respond(answers)
                            .await
                            .map_err(err)?;
                    }
                }
            }
            Ok(None)
        })?;
        let Some(via) = authed else {
            return Err(RemoteError::Login(crate::i18n::tr("Authentication failed")));
        };
        log(LogKind::Info, crate::i18n::tr(auth_message(via)));
        let sftp = rt.block_on(async {
            let channel = handle.channel_open_session().await.map_err(err)?;
            channel.request_subsystem(true, "sftp").await.map_err(err)?;
            SftpSession::new(channel.into_stream()).await.map_err(err)
        })?;
        let names = rt.block_on(async {
            let channel = handle.channel_open_session().await.ok()?;
            channel.request_subsystem(true, "sftp").await.ok()?;
            let raw = russh_sftp::client::RawSftpSession::new(channel.into_stream());
            raw.init().await.ok()?;
            Some(raw)
        });
        let cwd = rt.block_on(sftp.canonicalize(".")).unwrap_or_else(|_| "/".into());
        log(LogKind::Info, crate::i18n::tr("SFTP Connection Ready"));
        Ok(Sftp { rt, handle, sftp, names, cwd, log })
    }

    pub fn cd(&mut self, path: &str) -> Result<String, RemoteError> {
        let target = join(&self.cwd, path);
        (self.log)(LogKind::Command, format!("CWD {target}"));
        let p = self.rt.block_on(self.sftp.canonicalize(target)).map_err(failed)?;
        let meta = self.rt.block_on(self.sftp.metadata(p.clone())).map_err(failed)?;
        if !meta.is_dir() {
            return Err(RemoteError::Server(format!("{p}: not a directory")));
        }
        self.cwd = p;
        Ok(self.cwd.clone())
    }

    pub fn cdup(&mut self) -> Result<String, RemoteError> {
        let p = parent(&self.cwd);
        self.cd(&p)
    }

    pub fn list(&mut self) -> Result<Vec<FileEntry>, RemoteError> {
        let path = self.cwd.clone();
        self.list_path(&path)
    }

    pub fn list_path(&mut self, path: &str) -> Result<Vec<FileEntry>, RemoteError> {
        (self.log)(LogKind::Command, format!("LIST {path}"));
        let rows: Vec<(String, FileAttributes, Option<(String, String)>)> = match self.long_list(path) {
            Some(r) => r?,
            None => {
                let rd = self.rt.block_on(self.sftp.read_dir(path.to_string())).map_err(failed)?;
                rd.map(|e| (e.file_name(), e.metadata(), None)).collect()
            }
        };
        let mut out = Vec::new();
        for (name, m, who) in rows {
            if name == "." || name == ".." {
                continue;
            }
            let is_link = m.is_symlink();
            let mut is_dir = m.is_dir();
            if is_link {
                if let Ok(t) = self.rt.block_on(self.sftp.metadata(join(path, &name))) {
                    is_dir = t.is_dir();
                }
            }
            let mut e = attrs_to_entry(name, &m, is_dir, is_link);
            if let Some((o, g)) = who {
                (e.owner, e.group) = (o, g);
            }
            out.push(e);
        }
        (self.log)(LogKind::Info, crate::i18n::trf("%d Object(s) found.", &[&out.len().to_string()]));
        Ok(out)
    }

    /// Ordnerliste über den zweiten Kanal, mit Besitzer und Gruppe aus der Langform.
    /// None: kein zweiter Kanal.
    #[allow(clippy::type_complexity)]
    fn long_list(&mut self, path: &str) -> Option<Result<Vec<(String, FileAttributes, Option<(String, String)>)>, RemoteError>> {
        use russh_sftp::client::error::Error;
        let raw = self.names.as_ref()?;
        let fail = failed;
        Some(self.rt.block_on(async {
            let h = raw.opendir(path.to_string()).await.map_err(fail)?.handle;
            let mut rows = Vec::new();
            loop {
                match raw.readdir(h.as_str()).await {
                    Ok(n) => rows.extend(n.files.into_iter().map(|f| {
                        let who = owner_group(&f.longname);
                        (f.filename, f.attrs, who)
                    })),
                    Err(Error::Status(st)) if st.status_code == russh_sftp::protocol::StatusCode::Eof => break,
                    Err(e) => {
                        let _ = raw.close(h.as_str()).await;
                        return Err(fail(e));
                    }
                }
            }
            let _ = raw.close(h.as_str()).await;
            Ok(rows)
        }))
    }

    pub fn size(&mut self, path: &str) -> Option<u64> {
        self.rt.block_on(self.sftp.metadata(path.to_string())).ok().and_then(|m| m.size)
    }

    /// Änderungszeit (UTC wie MDTM), für die Regeln bei vorhandenen Dateien.
    pub fn mdtm(&mut self, path: &str) -> Option<chrono::NaiveDateTime> {
        let t = self.rt.block_on(self.sftp.metadata(path.to_string())).ok()?.mtime?;
        chrono::DateTime::from_timestamp(t as i64, 0).map(|d| d.naive_utc())
    }

    pub fn download(
        &mut self,
        remote: &str,
        local: &std::path::Path,
        resume_from: u64,
        limit_kbs: u64,
        abort: &Abort,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), RemoteError> {
        (self.log)(LogKind::Command, format!("RETR {remote}"));
        let sftp = &self.sftp;
        let mtime = self.rt.block_on(sftp.metadata(remote.to_string())).ok().and_then(|m| m.mtime);
        self.rt.block_on(async {
            let mut f = sftp.open(remote.to_string()).await.map_err(failed)?;
            let mut out = if resume_from > 0 {
                f.seek(std::io::SeekFrom::Start(resume_from)).await?;
                std::fs::OpenOptions::new().append(true).open(local)?
            } else {
                std::fs::File::create(local)?
            };
            let mut buf = vec![0u8; 64 * 1024];
            let mut done = resume_from;
            let mut throttle = Throttle::new(limit_kbs);
            loop {
                if abort.is_set() {
                    return Err(RemoteError::Aborted);
                }
                let n = f.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                std::io::Write::write_all(&mut out, &buf[..n])?;
                done += n as u64;
                progress(done);
                throttle.wait(n);
            }
            if let Some(t) = mtime {
                if let Some(dt) = chrono::DateTime::from_timestamp(t as i64, 0) {
                    crate::ftp::set_file_time(&out, dt.naive_utc());
                }
            }
            let _ = f.shutdown().await;
            Ok(())
        })
    }

    pub fn upload(
        &mut self,
        local: &std::path::Path,
        remote: &str,
        resume_from: u64,
        limit_kbs: u64,
        abort: &Abort,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), RemoteError> {
        (self.log)(LogKind::Command, format!("STOR {remote}"));
        let sftp = &self.sftp;
        let mtime = std::fs::metadata(local).ok().and_then(|m| m.modified().ok());
        self.rt.block_on(async {
            let flags = if resume_from > 0 {
                OpenFlags::WRITE | OpenFlags::CREATE
            } else {
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE
            };
            let mut f = sftp
                .open_with_flags(remote.to_string(), flags)
                .await
                .map_err(failed)?;
            let mut input = std::fs::File::open(local)?;
            if resume_from > 0 {
                f.seek(std::io::SeekFrom::Start(resume_from)).await?;
                std::io::Seek::seek(&mut input, std::io::SeekFrom::Start(resume_from))?;
            }
            let mut buf = vec![0u8; 64 * 1024];
            let mut done = resume_from;
            let mut throttle = Throttle::new(limit_kbs);
            loop {
                if abort.is_set() {
                    return Err(RemoteError::Aborted);
                }
                let n = std::io::Read::read(&mut input, &mut buf)?;
                if n == 0 {
                    break;
                }
                f.write_all(&buf[..n]).await?;
                done += n as u64;
                progress(done);
                throttle.wait(n);
            }
            f.shutdown().await?;
            if let Some(t) = mtime {
                let secs = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0);
                let attrs = FileAttributes { mtime: Some(secs), atime: Some(secs), ..FileAttributes::empty() };
                let _ = sftp.set_metadata(remote.to_string(), attrs).await;
            }
            Ok(())
        })
    }

    pub fn mkdir(&mut self, path: &str) -> Result<(), RemoteError> {
        (self.log)(LogKind::Command, format!("MKD {path}"));
        self.rt.block_on(self.sftp.create_dir(path.to_string())).map_err(failed)
    }

    pub fn rmdir(&mut self, path: &str) -> Result<(), RemoteError> {
        (self.log)(LogKind::Command, format!("RMD {path}"));
        self.rt.block_on(self.sftp.remove_dir(path.to_string())).map_err(failed)
    }

    pub fn delete(&mut self, path: &str) -> Result<(), RemoteError> {
        (self.log)(LogKind::Command, format!("DELE {path}"));
        self.rt.block_on(self.sftp.remove_file(path.to_string())).map_err(failed)
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), RemoteError> {
        (self.log)(LogKind::Command, format!("RNFR {from} / RNTO {to}"));
        self.rt
            .block_on(self.sftp.rename(from.to_string(), to.to_string()))
            .map_err(failed)
    }

    pub fn chmod(&mut self, path: &str, mode: u32) -> Result<(), RemoteError> {
        (self.log)(LogKind::Command, format!("SITE CHMOD {mode:o} {path}"));
        let attrs = FileAttributes { permissions: Some(mode), ..FileAttributes::empty() };
        self.rt
            .block_on(self.sftp.set_metadata(path.to_string(), attrs))
            .map_err(failed)
    }

    /// Besitzer und/oder Gruppe als Zahl setzen (SFTP 3 kennt keine Namen).
    pub fn chown(&mut self, path: &str, uid: Option<u32>, gid: Option<u32>) -> Result<(), RemoteError> {
        if uid.is_none() && gid.is_none() {
            return Ok(());
        }
        let srv = failed;
        // SFTP 3 schickt uid und gid immer zusammen: den fehlenden Wert vom Server holen,
        // sonst stünde dort 0 (root)
        let (uid, gid) = match (uid, gid) {
            (Some(u), Some(g)) => (u, g),
            _ => {
                let cur = self.rt.block_on(self.sftp.metadata(path.to_string())).map_err(srv)?;
                match (uid.or(cur.uid), gid.or(cur.gid)) {
                    (Some(u), Some(g)) => (u, g),
                    _ => return Err(RemoteError::Server(format!("{path}: uid/gid unknown"))),
                }
            }
        };
        (self.log)(LogKind::Command, format!("SITE CHOWN {uid}:{gid} {path}"));
        let attrs = FileAttributes { uid: Some(uid), gid: Some(gid), ..FileAttributes::empty() };
        self.rt.block_on(self.sftp.set_metadata(path.to_string(), attrs)).map_err(srv)
    }

    /// Benutzer und Gruppen des Servers, damit sich Namen wählen lassen. Leer, wenn er die Listen nicht
    /// hergibt, etwa weil die Anmeldung in einem Ordner eingesperrt ist.
    pub fn accounts(&mut self) -> Accounts {
        let read = |path: &str| {
            (self.log)(LogKind::Command, format!("RETR {path}"));
            let mut out = Vec::new();
            let r = self.rt.block_on(async {
                let f = self.sftp.open(path.to_string()).await.map_err(failed)?;
                f.take(1 << 20).read_to_end(&mut out).await.map_err(RemoteError::from)
            });
            if let Err(e) = r {
                (self.log)(LogKind::Info, format!("{path}: {e}"));
            }
            ids(&String::from_utf8_lossy(&out))
        };
        Accounts { users: read("/etc/passwd"), groups: read("/etc/group") }
    }

    pub fn noop(&mut self) -> Result<(), RemoteError> {
        self.rt
            .block_on(self.sftp.canonicalize("."))
            .map(|_| ())
            .map_err(failed)
    }

    pub fn quit(self) {
        let Sftp { rt, handle, sftp, names, .. } = self;
        rt.block_on(async {
            if let Some(n) = names {
                let _ = n.close_session();
            }
            let _ = sftp.close().await;
            let _ = handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
        });
    }
}

/// Namen mit Nummer, nach Namen sortiert.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Accounts {
    pub users: Vec<(String, u32)>,
    pub groups: Vec<(String, u32)>,
}

/// Zeilen wie in /etc/passwd und /etc/group: Name:x:Nummer:...
fn ids(text: &str) -> Vec<(String, u32)> {
    let mut v: Vec<(String, u32)> = text
        .lines()
        .filter_map(|l| {
            let mut f = l.trim().split(':');
            let name = f.next().filter(|n| !n.is_empty() && !n.starts_with(['#', '+', '-']))?;
            Some((name.to_string(), f.nth(1)?.parse().ok()?))
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Besitzer und Gruppe aus der Langform einer Liste (`ls -l`-Zeile), Felder 3 und 4.
fn owner_group(longname: &str) -> Option<(String, String)> {
    let f: Vec<&str> = longname.split_whitespace().collect();
    // Rechte wie "-rw-r--r--", Links, Besitzer, Gruppe, Größe ...
    let perm = f.first()?;
    if f.len() < 5 || perm.len() < 10 || !perm[1..].chars().take(9).all(|c| "rwxsStTl-+.".contains(c)) {
        return None;
    }
    Some((f[2].to_string(), f[3].to_string()))
}

fn attrs_to_entry(name: String, m: &FileAttributes, is_dir: bool, is_link: bool) -> FileEntry {
    let modified = m
        .mtime
        .and_then(|t| chrono::DateTime::from_timestamp(t as i64, 0))
        .map(|d| crate::files::utc_to_local_now_offset(d.naive_utc()));
    FileEntry {
        hidden: name.starts_with('.'),
        name,
        is_dir,
        is_link,
        size: if is_dir { 0 } else { m.size.unwrap_or(0) },
        modified,
        owner: m.user.clone().or_else(|| m.uid.map(|u| u.to_string())).unwrap_or_default(),
        group: m.group.clone().or_else(|| m.gid.map(|g| g.to_string())).unwrap_or_default(),
        attrib: m.permissions.map(|p| mode_string(p, is_dir, is_link)).unwrap_or_default(),
        is_drive: false,
        uid: m.uid,
        gid: m.gid,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn account_lines_give_names_and_numbers() {
        let text = "root:x:0:0:root:/root:/bin/bash\n# Kommentar:x:5\n+@nis:x:7\nwww-data:x:33:\nkaputt\nohne:x:\n";
        assert_eq!(super::ids(text), [("root".to_string(), 0), ("www-data".to_string(), 33)]);
    }

    struct AcceptAll;
    impl russh::client::Handler for AcceptAll {
        type Error = russh::Error;
        async fn check_server_key(&mut self, _key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
            Ok(true)
        }
    }

    #[test]
    fn server_key_is_asked_once_and_then_known() {
        use crate::remote::{RemoteError, SshTrust};
        use crate::sshkeys::{files::WinFs, known_hosts};
        let dir = std::env::temp_dir().join(format!("transfer-known-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let known = dir.join("known_hosts");
        let (port, fp, _) = testsrv::start();
        let go = |trust: SshTrust| {
            let rejected = std::sync::Arc::new(std::sync::Mutex::new(None));
            let r = super::Sftp::connect(&testsrv::options(port, trust), std::sync::Arc::new(|_, _| {}), rejected.clone()).map(|_| ());
            let asked: Option<crate::remote::TrustRequest> = rejected.lock().unwrap().take();
            (r, asked.and_then(|q| q.host_key))
        };
        let trust = SshTrust { known: known.clone(), ..Default::default() };

        let (r, key) = go(trust.clone());
        assert!(matches!(r, Err(RemoteError::Untrusted(_))), "unbekannt: erst fragen");
        let key = key.expect("Hostschlüssel zur Rückfrage");
        assert_eq!((key.port, key.sha256.as_str()), (port, fp.as_str()));

        // alter Fingerabdruck: verbindet ohne Frage und liefert den ganzen Schlüssel
        let old = SshTrust { old: vec![fp.clone()], ..trust.clone() };
        assert!(matches!(go(old.clone()), (Ok(()), None)));
        assert_eq!(*trust.learned.lock().unwrap(), [key.clone()]);

        // steht ein anderer Schlüssel da, hilft der alte Fingerabdruck nicht
        let other = known_hosts::HostKey { key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(), ..key.clone() };
        known_hosts::learn(&WinFs, &known, &other).unwrap();
        assert!(matches!(go(old), (Err(RemoteError::Untrusted(_)), Some(_))));

        known_hosts::learn(&WinFs, &known, &key).unwrap();
        assert!(matches!(go(trust), (Ok(()), None)), "jetzt bekannt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_keys_are_judged_by_known_hosts_first() {
        use super::{judge, HostKey, Judgement};
        let new = |host: &str| HostKey::new(host, 22, crate::sshkeys::openssh::generate(crate::sshkeys::openssh::KeyType::Ed25519, "").unwrap().public_key());
        let (seen, other) = (new("srv"), new("srv"));
        let trust = |old: &[&HostKey], once: &[&HostKey]| crate::remote::SshTrust { old: old.iter().map(|k| k.sha256.clone()).collect(), once: once.iter().map(|k| k.sha256.clone()).collect(), ..Default::default() };
        let line = |k: &HostKey| format!("srv {}\n", k.key);
        assert_eq!(judge("", &trust(&[], &[]), &seen), Judgement::Ask);
        assert_eq!(judge(&line(&seen), &trust(&[], &[]), &seen), Judgement::Accept);
        assert_eq!(judge("", &trust(&[&seen], &[]), &seen), Judgement::Learn, "früher angenommen");
        assert_eq!(judge("", &trust(&[&other], &[]), &seen), Judgement::Ask);
        assert_eq!(judge(&line(&other), &trust(&[&seen], &[]), &seen), Judgement::Ask, "known_hosts sagt etwas anderes");
        assert_eq!(judge(&line(&other), &trust(&[], &[&seen]), &seen), Judgement::Accept, "einmal angenommen");
        assert_eq!(judge(&format!("@revoked * {}\n", seen.key), &trust(&[&seen], &[&seen]), &seen), Judgement::Refuse);
    }

    #[test]
    fn kex_order_avoids_group_exchange_when_anything_else_fits() {
        // Hetzner Storage Box (ProFTPD mod_sftp): russh wählte group-exchange und scheiterte
        // mit "Key exchange init failed", ecdh-sha2-nistp256 und die festen Gruppen gehen.
        let kex = super::client_config(&crate::algos::Algos::default()).preferred.kex.to_vec();
        let pos = |n: russh::kex::Name| kex.iter().position(|k| *k == n).unwrap_or_else(|| panic!("{} fehlt", n.as_ref()));
        let gex = pos(russh::kex::DH_GEX_SHA256);
        assert!(pos(russh::kex::CURVE25519) < pos(russh::kex::ECDH_SHA2_NISTP256));
        for n in [russh::kex::ECDH_SHA2_NISTP256, russh::kex::ECDH_SHA2_NISTP384, russh::kex::ECDH_SHA2_NISTP521, russh::kex::DH_G16_SHA512, russh::kex::DH_G14_SHA256] {
            assert!(pos(n) < gex, "{} vor group-exchange", n.as_ref());
        }
        assert!(kex.contains(&russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT), "strict-kex bleibt");
        let cfg = super::client_config(&crate::algos::Algos::default());
        assert_eq!(cfg.keepalive_interval, Some(std::time::Duration::from_secs(30)));
    }

    #[test]
    fn chosen_algorithms_reach_russh() {
        let a = crate::algos::Algos { cipher: vec!["aes128-ctr".into(), "gibtsnicht".into()], mac: vec!["hmac-sha2-256".into()], kex: vec!["curve25519-sha256".into()], compress: true };
        let p = super::client_config(&a).preferred;
        assert_eq!(p.cipher.iter().map(|c| c.as_ref()).collect::<Vec<_>>(), ["aes128-ctr"], "Unbekanntes fällt weg");
        assert_eq!(p.mac.iter().map(|c| c.as_ref()).collect::<Vec<_>>(), ["hmac-sha2-256"]);
        assert_eq!(p.kex[0].as_ref(), "curve25519-sha256");
        assert!(p.kex.contains(&russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT), "Erweiterungen immer dabei");
        assert_eq!(p.compression[0].as_ref(), "zlib@openssh.com", "Kompression zuerst angeboten");
        let off = super::client_config(&crate::algos::Algos::default()).preferred;
        assert_eq!(off.compression.iter().map(|c| c.as_ref()).collect::<Vec<_>>(), ["none"]);
    }

    /// Nur Handshake gegen TRANSFER_PROBE_HOST (host:port), je Schlüsselaustausch einzeln.
    #[test]
    #[ignore]
    fn probe_kex() {
        let Ok(target) = std::env::var("TRANSFER_PROBE_HOST") else { return };
        let (host, port) = target.rsplit_once(':').map(|(h, p)| (h.to_string(), p.parse().unwrap())).unwrap_or((target.clone(), 22));
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let r = rt.block_on(russh::client::connect(std::sync::Arc::new(super::client_config(&crate::algos::Algos::default())), (host.clone(), port), AcceptAll));
        println!("Ergebnis: {}", match r { Ok(_) => "OK".to_string(), Err(e) => format!("{e} ({e:?})") });
        let mut variants: Vec<(String, Option<russh::kex::Name>)> = vec![("russh-Standard".into(), None)];
        for n in [russh::kex::DH_GEX_SHA256, russh::kex::ECDH_SHA2_NISTP256, russh::kex::DH_G16_SHA512, russh::kex::DH_G14_SHA256] {
            variants.push((n.as_ref().to_string(), Some(n)));
        }
        for (label, kex) in variants {
            let mut config = russh::client::Config::default();
            if let Some(k) = kex {
                config.preferred.kex = vec![k, russh::kex::EXTENSION_SUPPORT_AS_CLIENT, russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT].into();
            }
            let r = rt.block_on(russh::client::connect(std::sync::Arc::new(config), (host.clone(), port), AcceptAll));
            println!("{label}: {}", match r { Ok(_) => "OK".to_string(), Err(e) => format!("{e} ({e:?})") });
        }
    }

    use super::*;

    #[test]
    fn key_error_says_what_is_missing() {
        assert_eq!(key_error_text(&russh::keys::Error::KeyIsEncrypted, false), "Passphrase required");
        assert_eq!(key_error_text(&russh::keys::Error::KeyIsEncrypted, true), "Wrong passphrase");
        assert_eq!(key_error_text(&russh::keys::Error::KeyIsCorrupt, false), "Key file could not be read");
    }

    #[test]
    fn pageant_only_without_password() {
        assert!(use_pageant("", ""));
        assert!(!use_pageant("", "pw"));
        assert!(!use_pageant(r"C:\k\id", ""));
    }

    #[test]
    fn auth_message_names_the_method() {
        assert_eq!(auth_message(AuthVia::Password), "Keyboard Authentication, Password Sent.");
        assert_eq!(auth_message(AuthVia::Key), "Public key accepted.");
        assert_eq!(auth_message(AuthVia::Pageant), "Public key accepted (Pageant).");
    }

    fn connect_test() -> (Sftp, testsrv::Files) {
        testsrv::connect()
    }

    #[test]
    fn listing_shows_owner_names_and_keeps_the_numbers() {
        let (mut s, _) = connect_test();
        let list = s.list_path("/d").unwrap();
        let a = list.iter().find(|e| e.name == "a.txt").unwrap();
        let b = list.iter().find(|e| e.name == "b.txt").unwrap();
        assert_eq!((a.owner.as_str(), a.group.as_str(), a.uid, a.gid), ("pat", "pat", Some(1000), Some(1000)));
        assert_eq!((b.owner.as_str(), b.group.as_str(), b.uid, b.gid), ("root", "www-data", Some(0), Some(33)));
    }

    #[test]
    fn changing_only_the_owner_keeps_the_group() {
        let (mut s, files) = connect_test();
        s.chown("/d/b.txt", Some(1000), None).unwrap();
        let f = files.lock().unwrap()["/d/b.txt"].clone();
        assert_eq!((f.uid, f.gid), (Some(1000), Some(33)), "Gruppe darf nicht auf 0 springen");
        assert_eq!(f.permissions.map(|p| p & 0o7777), Some(0o600), "Rechte bleiben");
    }

    #[test]
    fn changing_only_the_group_keeps_the_owner() {
        let (mut s, files) = connect_test();
        s.chown("/d/a.txt", None, Some(33)).unwrap();
        let f = files.lock().unwrap()["/d/a.txt"].clone();
        assert_eq!((f.uid, f.gid), (Some(1000), Some(33)));
        s.chown("/d/a.txt", None, None).unwrap();
        assert_eq!(files.lock().unwrap()["/d/a.txt"].gid, Some(33), "nichts gewählt: nichts geschickt");
    }

    #[test]
    fn owner_and_group_come_from_the_long_listing() {
        assert_eq!(owner_group("-rw-r--r--    1 pat      www-data     5 Nov 17 10:00 a b.txt"), Some(("pat".into(), "www-data".into())));
        assert_eq!(owner_group("drwxr-xr-x 2 0 0 4096 Jan 01 1970 00:00 d"), Some(("0".into(), "0".into())));
        assert_eq!(owner_group(""), None);
        assert_eq!(owner_group("a.txt"), None, "Server ohne Langform");
    }

    #[test]
    fn candidates() {
        assert_eq!(passphrase_candidates("geheim", "pw"), vec![Some("geheim".to_string())]);
        assert_eq!(passphrase_candidates("", "pw"), vec![None, Some("pw".to_string())]);
        assert_eq!(passphrase_candidates("", ""), vec![None]);
    }
}

/// Kleiner SFTP-Server im Speicher für Tests: ein Ordner /d mit zwei Dateien, Namen nur in der
/// Langform der Liste (wie OpenSSH bei SFTP 3), uid/gid als Zahlen in den Attributen.
#[cfg(any(test, feature = "testsrv"))]
pub mod testsrv {
    use russh::server::{Auth, Msg, Session};
    use russh::{Channel, ChannelId};
    use russh_sftp::protocol::{Attrs, File, FileAttributes, Handle, Name, Status, StatusCode, Version};
    use std::collections::{BTreeMap, HashMap};
    use std::sync::{Arc, Mutex};

    pub type Files = Arc<Mutex<BTreeMap<String, FileAttributes>>>;

    /// Inhalt jeder Datei, passend zu `size: 5`
    pub const CONTENT: &[u8] = b"hallo";

    fn attrs(uid: u32, gid: u32, perm: u32) -> FileAttributes {
        FileAttributes { size: Some(5), uid: Some(uid), gid: Some(gid), permissions: Some(0o100000 | perm), atime: Some(0), mtime: Some(0), ..FileAttributes::empty() }
    }

    fn name_of(id: u32) -> Option<String> {
        match id {
            0 => Some("root".into()),
            1000 => Some("pat".into()),
            33 => Some("www-data".into()),
            _ => None,
        }
    }

    struct Ssh {
        files: Files,
        chans: HashMap<ChannelId, Channel<Msg>>,
    }

    impl russh::server::Handler for Ssh {
        type Error = anyhow::Error;
        async fn auth_password(&mut self, _u: &str, _p: &str) -> Result<Auth, Self::Error> {
            Ok(Auth::Accept)
        }
        async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: russh::server::ChannelOpenHandle, _s: &mut Session) -> Result<(), Self::Error> {
            self.chans.insert(channel.id(), channel);
            reply.accept().await;
            Ok(())
        }
        async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
            match (name, self.chans.remove(&id)) {
                ("sftp", Some(ch)) => {
                    session.channel_success(id)?;
                    let fs = Fs { files: self.files.clone(), done: false };
                    tokio::spawn(russh_sftp::server::run(ch.into_stream(), fs));
                }
                _ => session.channel_failure(id)?,
            }
            Ok(())
        }
    }

    struct Fs {
        files: Files,
        done: bool,
    }

    fn ok(id: u32) -> Status {
        Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en".into() }
    }

    impl russh_sftp::server::Handler for Fs {
        type Error = StatusCode;
        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }
        async fn init(&mut self, _v: u32, _e: HashMap<String, String>) -> Result<Version, Self::Error> {
            Ok(Version::new())
        }
        async fn realpath(&mut self, id: u32, _p: String) -> Result<Name, Self::Error> {
            Ok(Name { id, files: vec![File::dummy("/d")] })
        }
        async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
            self.done = false;
            Ok(Handle { id, handle: path })
        }
        async fn readdir(&mut self, id: u32, _h: String) -> Result<Name, Self::Error> {
            if std::mem::replace(&mut self.done, true) {
                return Err(StatusCode::Eof);
            }
            let files = self.files.lock().unwrap();
            let list = files
                .iter()
                .map(|(p, a)| {
                    // Langform mit Namen, Attribute ohne (SFTP 3 kennt dort nur Zahlen)
                    let mut shown = a.clone();
                    shown.user = name_of(a.uid.unwrap_or(0));
                    shown.group = name_of(a.gid.unwrap_or(0));
                    let mut f = File::new(p.rsplit('/').next().unwrap(), shown);
                    f.attrs = a.clone();
                    f
                })
                .collect();
            Ok(Name { id, files: list })
        }
        async fn close(&mut self, id: u32, _h: String) -> Result<Status, Self::Error> {
            Ok(ok(id))
        }
        async fn open(&mut self, id: u32, filename: String, _f: russh_sftp::protocol::OpenFlags, _a: FileAttributes) -> Result<Handle, Self::Error> {
            if self.files.lock().unwrap().contains_key(&filename) {
                Ok(Handle { id, handle: filename })
            } else {
                Err(StatusCode::NoSuchFile)
            }
        }
        async fn read(&mut self, id: u32, _h: String, offset: u64, _len: u32) -> Result<russh_sftp::protocol::Data, Self::Error> {
            if offset >= CONTENT.len() as u64 {
                return Err(StatusCode::Eof);
            }
            Ok(russh_sftp::protocol::Data { id, data: CONTENT[offset as usize..].to_vec() })
        }
        async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
            self.stat(id, handle).await
        }
        async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
            self.files.lock().unwrap().get(&path).cloned().map(|attrs| Attrs { id, attrs }).ok_or(StatusCode::NoSuchFile)
        }
        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
            self.stat(id, path).await
        }
        async fn setstat(&mut self, id: u32, path: String, a: FileAttributes) -> Result<Status, Self::Error> {
            let mut files = self.files.lock().unwrap();
            let f = files.get_mut(&path).ok_or(StatusCode::NoSuchFile)?;
            if a.uid.is_some() || a.gid.is_some() {
                // wie ein echter Server: UIDGID setzt immer beide Werte
                f.uid = Some(a.uid.unwrap_or(0));
                f.gid = Some(a.gid.unwrap_or(0));
            }
            if let Some(m) = a.permissions {
                f.permissions = Some(0o100000 | (m & 0o7777));
            }
            Ok(ok(id))
        }
    }

    pub fn connect() -> (super::Sftp, Files) {
        let (port, fp, files) = start();
        let trust = crate::remote::SshTrust { once: vec![fp], ..Default::default() };
        let s = super::Sftp::connect(&options(port, trust), Arc::new(|_, _| {}), Arc::new(Mutex::new(None))).expect("Verbindung zum Testserver");
        (s, files)
    }

    /// Wie `connect`, dazu ein Aufruf, der die Verbindung abreißen lässt.
    pub fn connect_cut() -> (super::Sftp, impl FnOnce()) {
        use std::net::{Shutdown, TcpListener, TcpStream};
        let (port, fp, _) = start();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let front = l.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (a, _) = l.accept().unwrap();
            let b = TcpStream::connect(("127.0.0.1", port)).unwrap();
            tx.send((a.try_clone().unwrap(), b.try_clone().unwrap())).unwrap();
            let (mut a2, mut b2) = (a.try_clone().unwrap(), b.try_clone().unwrap());
            std::thread::spawn(move || std::io::copy(&mut a2, &mut b2));
            let (mut a, mut b) = (a, b);
            let _ = std::io::copy(&mut b, &mut a);
        });
        let trust = crate::remote::SshTrust { once: vec![fp], ..Default::default() };
        let s = super::Sftp::connect(&options(front, trust), Arc::new(|_, _| {}), Arc::new(Mutex::new(None))).expect("Verbindung zum Testserver");
        let (a, b) = rx.recv().unwrap();
        (s, move || {
            let _ = a.shutdown(Shutdown::Both);
            let _ = b.shutdown(Shutdown::Both);
        })
    }

    pub fn options(port: u16, trust: crate::remote::SshTrust) -> super::SftpOptions {
        super::SftpOptions {
            host: "127.0.0.1".into(),
            port,
            user: "pat".into(),
            pass: "pw".into(),
            key_file: String::new(),
            key_pass: String::new(),
            timeout: std::time::Duration::from_secs(5),
            trust,
            bind: None,
            sock: Default::default(),
            algos: Default::default(),
            compress_not_lan: false,
            default_keys: Vec::new(),
            proxy: None,
        }
    }

    /// Startet den Server, gibt Port, Fingerabdruck und den Dateibestand zurück.
    pub fn start() -> (u16, String, Files) {
        let files: Files = Arc::new(Mutex::new(BTreeMap::from([
            ("/d/a.txt".to_string(), attrs(1000, 1000, 0o644)),
            ("/d/b.txt".to_string(), attrs(0, 33, 0o600)),
        ])));
        let key = russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
        let fp = key.public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string();
        let config = Arc::new(russh::server::Config { keys: vec![key], ..Default::default() });
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = std_listener.local_addr().unwrap().port();
        std_listener.set_nonblocking(true).unwrap();
        let shared = files.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
                while let Ok((tcp, _)) = listener.accept().await {
                    let ssh = Ssh { files: shared.clone(), chans: HashMap::new() };
                    let config = config.clone();
                    tokio::spawn(async move {
                        if let Ok(s) = russh::server::run_stream(config, tcp, ssh).await {
                            let _ = s.await;
                        }
                    });
                }
            });
        });
        (port, fp, files)
    }
}
