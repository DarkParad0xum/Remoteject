//! Kleiner SSH-Server für Tests, nur auf 127.0.0.1: curve25519-sha256, ssh-ed25519,
//! aes256-gcm@openssh.com und der Kanal `direct-tcpip`, den `ssh.exe -W` öffnet. Gerade so viel, dass
//! das echte `ssh.exe` sich anmeldet und Bytes durchreicht, kein Server für den Betrieb. Dazu eine
//! Spiel-Shell im Kanal `session` (eingebautes Terminal): Prompt `test$ `, gibt Eingaben zurück,
//! `exit` endet mit Code 0.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use ed25519_dalek::{Signer, SigningKey, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};
use std::io::{Error, Read, Result, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const VERSION: &str = "SSH-2.0-RdpmTest";

#[derive(Clone)]
pub enum Login {
    /// Anmeldeart `password`
    Password(String),
    /// Anmeldeart `keyboard-interactive`: Fragen und richtige Antworten
    Interactive(Vec<(String, String)>),
    /// Anmeldeart `publickey` mit genau diesem Schlüssel (Blob wie in der .pub-Datei)
    Key(Vec<u8>),
}

#[derive(Clone)]
pub struct Config {
    /// Bestimmt den Hostschlüssel
    pub seed: u8,
    pub login: Login,
    pub banner: String,
    /// Weiterleitung erlaubt (`AllowTcpForwarding`)
    pub forward: bool,
}

impl Config {
    pub fn new(login: Login) -> Config {
        Config { seed: 7, login, banner: String::new(), forward: true }
    }
}

#[derive(Default, Debug)]
pub struct Log {
    pub clients: usize,
    pub user: String,
    /// Kennwörter und Antworten, in dieser Reihenfolge
    pub tried: Vec<String>,
    pub signed_in: usize,
    /// Ziele der Weiterleitungen
    pub targets: Vec<(String, u32)>,
    /// Größe aus `pty-req` (Spalten, Zeilen)
    pub pty: Option<(u32, u32)>,
    /// Größen aus `window-change`, in dieser Reihenfolge
    pub resized: Vec<(u32, u32)>,
    /// Gestartete Shells
    pub shells: usize,
    /// Eingaben an die Shell, Zeile für Zeile
    pub lines: Vec<String>,
}

/// Prompt der Spiel-Shell
pub const PROMPT: &str = "test$ ";

pub struct TestSsh {
    pub port: u16,
    pub log: Arc<Mutex<Log>>,
    stop: Arc<AtomicBool>,
    clients: Arc<Mutex<Vec<TcpStream>>>,
}

impl TestSsh {
    pub fn start(cfg: Config) -> TestSsh {
        Self::start_on(0, cfg)
    }

    pub fn start_on(port: u16, cfg: Config) -> TestSsh {
        let l = TcpListener::bind(("127.0.0.1", port)).expect("Port frei");
        l.set_nonblocking(true).unwrap();
        let s = TestSsh { port: l.local_addr().unwrap().port(), log: Default::default(), stop: Default::default(), clients: Default::default() };
        let (log, stop, clients) = (s.log.clone(), s.stop.clone(), s.clients.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let Ok((c, _)) = l.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                c.set_nonblocking(false).unwrap();
                let _ = c.set_nodelay(true);
                clients.lock().unwrap().push(c.try_clone().unwrap());
                log.lock().unwrap().clients += 1;
                let (log, cfg) = (log.clone(), cfg.clone());
                std::thread::spawn(move || {
                    let end = c.try_clone().unwrap();
                    let _ = Conn::new(c).and_then(|c| c.run(&cfg, &log));
                    let _ = end.shutdown(Shutdown::Both);
                });
            }
        });
        s
    }

    /// Trennt alle Verbindungen.
    pub fn kick(&self) {
        for c in self.clients.lock().unwrap().drain(..) {
            let _ = c.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for TestSsh {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.kick();
    }
}

fn bad(what: &str) -> Error {
    Error::other(what.to_string())
}

// ---- Datentypen (RFC 4251) -------------------------------------------------------------

#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn msg(kind: u8) -> Out {
        Out(vec![kind])
    }
    fn u32(mut self, v: u32) -> Out {
        self.0.extend(v.to_be_bytes());
        self
    }
    fn bool(mut self, v: bool) -> Out {
        self.0.push(v as u8);
        self
    }
    fn str(self, v: impl AsRef<[u8]>) -> Out {
        let v = v.as_ref();
        let mut o = self.u32(v.len() as u32);
        o.0.extend(v);
        o
    }
    fn mpint(self, v: &[u8]) -> Out {
        let v = &v[v.iter().position(|b| *b != 0).unwrap_or(v.len())..];
        if v.first().is_some_and(|b| b & 0x80 != 0) {
            self.str([&[0], v].concat())
        } else {
            self.str(v)
        }
    }
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or_else(|| bad("Paket zu kurz"))?;
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn text(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
}

// ---- Pakete ----------------------------------------------------------------------------

struct Cipher {
    aead: Aes256Gcm,
    iv: [u8; 12],
}

impl Cipher {
    fn new(key: &[u8], iv: &[u8]) -> Cipher {
        Cipher { aead: Aes256Gcm::new_from_slice(key).unwrap(), iv: iv[..12].try_into().unwrap() }
    }
    fn nonce(&mut self) -> Nonce<aes_gcm::aead::consts::U12> {
        let n = self.iv;
        let count = u64::from_be_bytes(n[4..].try_into().unwrap()).wrapping_add(1);
        self.iv[4..].copy_from_slice(&count.to_be_bytes());
        n.into()
    }
}

struct Sender {
    stream: TcpStream,
    cipher: Option<Cipher>,
}

impl Sender {
    fn send(&mut self, o: Out) -> Result<()> {
        let block = if self.cipher.is_some() { 16 } else { 8 };
        // Die Länge zählt nur unverschlüsselt zum Block
        let head = if self.cipher.is_some() { 1 } else { 5 };
        let mut pad = block - (head + o.0.len()) % block;
        if pad < 4 {
            pad += block;
        }
        let len = ((1 + o.0.len() + pad) as u32).to_be_bytes();
        let mut body = vec![pad as u8];
        body.extend(&o.0);
        body.resize(body.len() + pad, 0);
        let body = match &mut self.cipher {
            None => body,
            Some(c) => {
                let nonce = c.nonce();
                c.aead.encrypt(&nonce, Payload { msg: &body, aad: &len }).map_err(|_| bad("verschlüsseln"))?
            }
        };
        self.stream.write_all(&[&len[..], &body].concat())
    }
}

struct Conn {
    read: TcpStream,
    open: Option<Cipher>,
    send: Arc<Mutex<Sender>>,
}

impl Conn {
    fn new(s: TcpStream) -> Result<Conn> {
        Ok(Conn { read: s.try_clone()?, open: None, send: Arc::new(Mutex::new(Sender { stream: s, cipher: None })) })
    }

    fn send(&self, o: Out) -> Result<()> {
        self.send.lock().unwrap().send(o)
    }

    /// Nächstes Paket, ohne die, die nichts bedeuten.
    fn recv(&mut self) -> Result<Vec<u8>> {
        loop {
            let mut len = [0u8; 4];
            self.read.read_exact(&mut len)?;
            let n = u32::from_be_bytes(len) as usize;
            if n > 300_000 {
                return Err(bad("Paket zu groß"));
            }
            let mut body = vec![0; n + if self.open.is_some() { 16 } else { 0 }];
            self.read.read_exact(&mut body)?;
            if let Some(c) = &mut self.open {
                let nonce = c.nonce();
                body = c.aead.decrypt(&nonce, Payload { msg: &body, aad: &len }).map_err(|_| bad("entschlüsseln"))?;
            }
            let pad = *body.first().ok_or_else(|| bad("leer"))? as usize;
            let end = body.len().checked_sub(pad).filter(|e| *e > 1).ok_or_else(|| bad("Auffüllung"))?;
            let p = body[1..end].to_vec();
            match p[0] {
                1 => return Err(bad("Client trennt")),
                2..=4 => {}
                _ => return Ok(p),
            }
        }
    }

    fn expect(&mut self, kind: u8) -> Result<Vec<u8>> {
        let p = self.recv()?;
        if p[0] == kind {
            Ok(p)
        } else {
            Err(bad(&format!("Nachricht {} statt {kind}", p[0])))
        }
    }

    fn run(mut self, cfg: &Config, log: &Arc<Mutex<Log>>) -> Result<()> {
        let session = self.handshake(cfg)?;
        self.expect(5)?;
        self.send(Out::msg(6).str("ssh-userauth"))?;
        if !cfg.banner.is_empty() {
            self.send(Out::msg(53).str(&cfg.banner).str(""))?;
        }
        self.sign_in(cfg, log, &session)?;
        log.lock().unwrap().signed_in += 1;
        self.serve(cfg, log)
    }

    /// Schlüsseltausch (RFC 4253, RFC 8731); gibt die Kennung der Sitzung zurück.
    fn handshake(&mut self, cfg: &Config) -> Result<Vec<u8>> {
        self.send.lock().unwrap().stream.write_all(format!("{VERSION}\r\n").as_bytes())?;
        let mut theirs = Vec::new();
        while !theirs.ends_with(b"\n") {
            let mut b = [0u8; 1];
            self.read.read_exact(&mut b)?;
            theirs.push(b[0]);
        }
        let theirs = String::from_utf8_lossy(&theirs).trim_end().to_string();
        let mut init = Out::msg(20);
        init.0.extend([0x5a; 16]);
        for names in ["curve25519-sha256", "ssh-ed25519", "aes256-gcm@openssh.com", "aes256-gcm@openssh.com", "hmac-sha2-256", "hmac-sha2-256", "none", "none", "", ""] {
            init = init.str(names);
        }
        let init = init.bool(false).u32(0).0;
        self.send(Out(init.clone()))?;
        let their_init = self.expect(20)?;
        let q = self.expect(30)?;
        let q_c: [u8; 32] = In(&q[1..]).bytes()?.try_into().map_err(|_| bad("Schlüssel"))?;

        let host = SigningKey::from_bytes(&[cfg.seed; 32]);
        let host_blob = Out::default().str("ssh-ed25519").str(host.verifying_key().as_bytes()).0;
        let eph = x25519_dalek::StaticSecret::from(rand::random::<[u8; 32]>());
        let q_s = x25519_dalek::PublicKey::from(&eph);
        let k = Out::default().mpint(eph.diffie_hellman(&q_c.into()).as_bytes()).0;
        let mut h = Out::default().str(&theirs).str(VERSION).str(&their_init).str(&init).str(&host_blob).str(q_c).str(q_s.as_bytes()).0;
        h.extend(&k);
        let h = Sha256::digest(&h).to_vec();
        let sig = Out::default().str("ssh-ed25519").str(host.sign(&h).to_bytes()).0;
        self.send(Out::msg(31).str(&host_blob).str(q_s.as_bytes()).str(sig))?;
        self.send(Out::msg(21))?;
        let key = |x: u8| Sha256::digest([&k[..], &h, &[x], &h].concat());
        self.send.lock().unwrap().cipher = Some(Cipher::new(&key(b'D'), &key(b'B')));
        self.expect(21)?;
        self.open = Some(Cipher::new(&key(b'C'), &key(b'A')));
        Ok(h)
    }

    fn sign_in(&mut self, cfg: &Config, log: &Mutex<Log>, session: &[u8]) -> Result<()> {
        let method = match &cfg.login {
            Login::Password(_) => "password",
            Login::Interactive(_) => "keyboard-interactive",
            Login::Key(_) => "publickey",
        };
        for _ in 0..12 {
            let p = self.expect(50)?;
            let mut r = In(&p[1..]);
            log.lock().unwrap().user = r.text()?;
            r.bytes()?;
            let asked = r.text()?;
            let ok = match &cfg.login {
                _ if asked != method => false,
                Login::Password(want) => {
                    r.u8()?;
                    let got = r.text()?;
                    log.lock().unwrap().tried.push(got.clone());
                    got == *want
                }
                Login::Interactive(prompts) => {
                    let mut o = Out::msg(60).str("").str("").str("").u32(prompts.len() as u32);
                    for (p, _) in prompts {
                        o = o.str(p).bool(false);
                    }
                    self.send(o)?;
                    let a = self.expect(61)?;
                    let mut a = In(&a[1..]);
                    let mut ok = a.u32()? as usize == prompts.len();
                    for (_, want) in prompts {
                        let got = a.text()?;
                        ok &= got == *want;
                        log.lock().unwrap().tried.push(got);
                    }
                    ok
                }
                Login::Key(want) => {
                    let signed = r.u8()? != 0;
                    let (alg, blob) = (r.text()?, r.bytes()?);
                    if blob == want && !signed {
                        self.send(Out::msg(60).str(alg).str(blob))?;
                        continue;
                    }
                    let content = [&Out::default().str(session).0, &p[..p.len() - r.0.len()]].concat();
                    blob == want && Self::signature_ok(blob, &content, r.bytes()?).is_some()
                }
            };
            if ok {
                return self.send(Out::msg(52));
            }
            self.send(Out::msg(51).str(method).bool(false))?;
        }
        Err(bad("zu viele Versuche"))
    }

    fn signature_ok(blob: &[u8], content: &[u8], sig: &[u8]) -> Option<()> {
        let (mut b, mut s) = (In(blob), In(sig));
        (b.bytes().ok()? == b"ssh-ed25519" && s.bytes().ok()? == b"ssh-ed25519").then_some(())?;
        let key = VerifyingKey::from_bytes(b.bytes().ok()?.try_into().ok()?).ok()?;
        key.verify(content, &ed25519_dalek::Signature::from_slice(s.bytes().ok()?).ok()?).ok()
    }

    /// Eingabe an die Spiel-Shell: gibt Zeichen zurück wie ein Terminal mit Echo, nach Enter folgt
    /// der Prompt. `true`, wenn `exit` eingegeben wurde.
    fn shell_input(&self, d: &[u8], line: &mut Vec<u8>, peer: u32, log: &Mutex<Log>) -> Result<bool> {
        let mut out = Vec::new();
        let mut exit = false;
        for &b in d {
            match b {
                b'\r' | b'\n' => {
                    out.extend(b"\r\n");
                    let text = String::from_utf8_lossy(line).into_owned();
                    line.clear();
                    log.lock().unwrap().lines.push(text.clone());
                    if text.trim() == "exit" {
                        exit = true;
                        break;
                    }
                    out.extend(PROMPT.as_bytes());
                }
                // Rückschritt
                8 | 0x7f => {
                    if line.pop().is_some() {
                        out.extend(b"\x08 \x08");
                    }
                }
                _ => {
                    line.push(b);
                    out.push(b);
                }
            }
        }
        if !out.is_empty() {
            self.send(Out::msg(94).u32(peer).str(out))?;
        }
        Ok(exit)
    }

    /// Ein Kanal nach dem anderen (RFC 4254): `direct-tcpip` oder `session` mit Spiel-Shell.
    fn serve(&mut self, cfg: &Config, log: &Mutex<Log>) -> Result<()> {
        let mut target: Option<TcpStream> = None;
        let window = Arc::new((Mutex::new(0usize), Condvar::new()));
        let mut peer = 0;
        // Kanal `session` offen; angefangene Zeile der Shell
        let mut session = false;
        let mut line = Vec::new();
        loop {
            let p = self.recv()?;
            let mut r = In(&p[1..]);
            match p[0] {
                80 => {
                    r.bytes()?;
                    if r.u8()? != 0 {
                        self.send(Out::msg(82))?;
                    }
                }
                90 => {
                    let kind = r.text()?;
                    peer = r.u32()?;
                    let (win, max) = (r.u32()? as usize, r.u32()? as usize);
                    if kind == "session" {
                        session = true;
                        line.clear();
                        self.send(Out::msg(91).u32(peer).u32(0).u32(1 << 30).u32(32 * 1024))?;
                        continue;
                    }
                    session = false;
                    if kind != "direct-tcpip" {
                        self.send(Out::msg(92).u32(peer).u32(3).str("unknown channel type").str(""))?;
                        continue;
                    }
                    let (host, port) = (r.text()?, r.u32()?);
                    log.lock().unwrap().targets.push((host.clone(), port));
                    if !cfg.forward {
                        self.send(Out::msg(92).u32(peer).u32(1).str("open failed").str(""))?;
                        continue;
                    }
                    // Nur dieser Rechner, egal welcher Name verlangt ist
                    let Ok(t) = TcpStream::connect(("127.0.0.1", port as u16)) else {
                        self.send(Out::msg(92).u32(peer).u32(2).str("Connection refused").str(""))?;
                        continue;
                    };
                    *window.0.lock().unwrap() = win;
                    self.send(Out::msg(91).u32(peer).u32(0).u32(1 << 30).u32(32 * 1024))?;
                    let (mut t2, send, window) = (t.try_clone()?, self.send.clone(), window.clone());
                    target = Some(t);
                    std::thread::spawn(move || -> Result<()> {
                        let mut buf = vec![0u8; max.min(32 * 1024)];
                        loop {
                            let free = {
                                let mut w = window.0.lock().unwrap();
                                while *w == 0 {
                                    w = window.1.wait(w).unwrap();
                                }
                                (*w).min(buf.len())
                            };
                            let n = t2.read(&mut buf[..free]).unwrap_or(0);
                            if n == 0 {
                                send.lock().unwrap().send(Out::msg(96).u32(peer))?;
                                return send.lock().unwrap().send(Out::msg(97).u32(peer));
                            }
                            *window.0.lock().unwrap() -= n;
                            send.lock().unwrap().send(Out::msg(94).u32(peer).str(&buf[..n]))?;
                        }
                    });
                }
                93 => {
                    r.u32()?;
                    *window.0.lock().unwrap() += r.u32()? as usize;
                    window.1.notify_all();
                }
                98 => {
                    r.u32()?;
                    let (what, reply) = (r.text()?, r.u8()? != 0);
                    let ok = match what.as_str() {
                        "pty-req" if session => {
                            r.bytes()?;
                            log.lock().unwrap().pty = Some((r.u32()?, r.u32()?));
                            true
                        }
                        "window-change" if session => {
                            log.lock().unwrap().resized.push((r.u32()?, r.u32()?));
                            true
                        }
                        "shell" if session => {
                            log.lock().unwrap().shells += 1;
                            if reply {
                                self.send(Out::msg(99).u32(peer))?;
                            }
                            self.send(Out::msg(94).u32(peer).str(PROMPT))?;
                            continue;
                        }
                        _ => false,
                    };
                    if reply {
                        self.send(Out::msg(if ok { 99 } else { 100 }).u32(peer))?;
                    }
                }
                94 => {
                    r.u32()?;
                    let d = r.bytes()?;
                    self.send(Out::msg(93).u32(peer).u32(d.len() as u32))?;
                    if session {
                        if self.shell_input(d, &mut line, peer, log)? {
                            // `exit`: Code 0, dann zu
                            self.send(Out::msg(98).u32(peer).str("exit-status").bool(false).u32(0))?;
                            self.send(Out::msg(96).u32(peer))?;
                            self.send(Out::msg(97).u32(peer))?;
                            session = false;
                        }
                    } else if let Some(t) = &mut target {
                        let _ = t.write_all(d);
                    }
                }
                97 => {
                    if let Some(t) = target.take() {
                        let _ = t.shutdown(Shutdown::Both);
                    }
                }
                _ => {}
            }
        }
    }
}
