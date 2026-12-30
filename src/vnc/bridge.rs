//! Brücke zwischen der Ansicht (noVNC in WebView2, kann nur WebSocket) und dem VNC-Server.
//!
//! Lauscht nur auf 127.0.0.1, freier Port. Ein zufälliger Token im Pfad gilt für Seite, Dateien und
//! WebSocket; `Host` und `Origin` müssen stimmen, sonst käme eine fremde Webseite im Browser über
//! DNS-Rebinding heran. Nach der ersten WebSocket-Verbindung schließt der Listener, kommt keine, nach
//! einer Frist. Den Weg zum Server kennt die Brücke nur als [`Route`] (TCP oder
//! `ssh.exe -W`, `ssh.rs`). Alles läuft in eigenen Threads, die mit [`Stop`] enden.

use super::ws::{self, Frame, WsError};
use crate::i18n::{t, tf};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// So lange darf die Ansicht brauchen, bis ihre WebSocket-Verbindung steht (WebView2 kalt gestartet).
pub const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Frist für die Verbindung zum VNC-Server, über alle Adressen des Namens zusammen.
const DIAL_TIMEOUT: Duration = Duration::from_secs(12);
/// Frist für eine Anfrage der Seite.
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
/// Frist für den Abschied des Browsers nach dem Close-Rahmen.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_HEADER: usize = 16 * 1024;
/// Gleichzeitige Verbindungen vor der WebSocket-Verbindung (der Browser öffnet bis zu 6 je Host)
const MAX_HANDLERS: usize = 32;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- Ende der Sitzung -----------------------------------------------------------------

type Closer = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct StopInner {
    done: AtomicBool,
    closers: Mutex<Vec<Closer>>,
}

/// Gemeinsames Ende aller Threads einer Brücke. Wer blockierend liest oder schreibt (Socket, Pipe
/// eines Programms), hinterlegt mit `on_stop`, wie man ihn löst.
#[derive(Clone, Default)]
pub struct Stop(Arc<StopInner>);

impl Stop {
    pub fn is_set(&self) -> bool {
        self.0.done.load(Ordering::SeqCst)
    }

    /// Läuft beim Ende, sofort, wenn es schon da ist.
    pub fn on_stop(&self, f: impl FnOnce() + Send + 'static) {
        let mut v = lock(&self.0.closers);
        if self.is_set() {
            drop(v);
            f();
        } else {
            v.push(Box::new(f));
        }
    }

    pub fn trigger(&self) {
        let closers = {
            let mut v = lock(&self.0.closers);
            self.0.done.store(true, Ordering::SeqCst);
            std::mem::take(&mut *v)
        };
        for f in closers {
            f();
        }
    }
}

/// Socket, dessen Lesen und Schreiben mit `Stop` endet. `shutdown` allein reicht unter Windows
/// nicht: ein schon wartendes `recv` löst es erst, wenn auch die Gegenstelle schließt, bei einem
/// toten Server also nie. Deshalb nicht blockierend, gewartet wird in kurzen Schritten.
struct Sock {
    stream: TcpStream,
    stop: Stop,
}

impl Sock {
    fn new(stream: TcpStream, stop: &Stop) -> std::io::Result<Sock> {
        stream.set_nonblocking(true)?;
        Ok(Sock { stream, stop: stop.clone() })
    }

    fn try_clone(&self) -> std::io::Result<Sock> {
        Ok(Sock { stream: self.stream.try_clone()?, stop: self.stop.clone() })
    }

    /// Wiederholt `op`, bis es nicht mehr warten müsste; nach dem Ende `NotConnected`.
    fn run<T>(&self, events: i16, mut op: impl FnMut(&TcpStream) -> std::io::Result<T>) -> std::io::Result<T> {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{WSAPoll, WSAPOLLFD};
        loop {
            if self.stop.is_set() {
                return Err(std::io::ErrorKind::NotConnected.into());
            }
            match op(&self.stream) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let mut fd = WSAPOLLFD { fd: self.stream.as_raw_socket() as _, events, revents: 0 };
                    // SAFETY: ein gültiger Eintrag, der Socket lebt mit `self`
                    if unsafe { WSAPoll(&mut fd, 1, 200) } < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                r => return r,
            }
        }
    }
}

impl Read for Sock {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.run(windows_sys::Win32::Networking::WinSock::POLLRDNORM, |mut s| s.read(buf))
    }
}

impl Write for Sock {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.run(windows_sys::Win32::Networking::WinSock::POLLWRNORM, |mut s| s.write(buf))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// ---- Weg zum Server -------------------------------------------------------------------

/// Offene Verbindung zum VNC-Server. Ein Lesefehler mit eigenem Text (`io::Error::other`) kommt so
/// beim Benutzer an, mit `PermissionDenied` als `End::Failed`. `Ok(0)`: der Server hat geschlossen.
pub struct Link {
    pub read: Box<dyn Read + Send>,
    pub write: Box<dyn Write + Send>,
}

/// Wie die Brücke den VNC-Server erreicht. `open` läuft im Thread der Sitzung und darf dauern,
/// hinterlegt aber bei `stop`, wie sich die Verbindung (oder das Programm) beenden lässt. `stop`
/// selbst löst es nicht aus, auch nicht bei einem Fehler: danach zählt kein Grund mehr.
pub trait Route: Send + Sync + 'static {
    fn open(&self, stop: &Stop) -> Result<Link, End>;
}

/// Lebenszeichen auf einer stillen Verbindung: ohne sie bliebe ein weggefallener Server (Netz weg,
/// Rechner aus) unbemerkt, solange niemand etwas tut, und Firewalls vergäßen die Verbindung.
/// Gemeldet wird der Verlust nach gut einer Minute.
fn keep_alive(s: &TcpStream) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::*;
    let set = |level: i32, name: i32, v: u32| {
        // SAFETY: lebender Socket, die Option liest vier Bytes
        unsafe { setsockopt(s.as_raw_socket() as SOCKET, level, name, (&v as *const u32).cast(), 4) };
    };
    set(IPPROTO_TCP, TCP_KEEPIDLE, 30);
    set(IPPROTO_TCP, TCP_KEEPINTVL, 5);
    set(IPPROTO_TCP, TCP_KEEPCNT, 6);
    set(SOL_SOCKET, SO_KEEPALIVE, 1);
}

pub struct TcpRoute {
    pub host: String,
    pub port: u16,
}

impl Route for TcpRoute {
    fn open(&self, stop: &Stop) -> Result<Link, End> {
        let host = self.host.trim().trim_start_matches('[').trim_end_matches(']');
        let port = self.port.to_string();
        let addrs: Vec<_> = match (host, self.port).to_socket_addrs() {
            Ok(a) => a.collect(),
            Err(_) => return Err(End::Lost(tf("Der Name {} lässt sich nicht auflösen.", "The name {} cannot be resolved.", &[host]))),
        };
        let deadline = Instant::now() + DIAL_TIMEOUT;
        let mut last = None;
        for (i, a) in addrs.iter().enumerate() {
            let left = deadline.saturating_duration_since(Instant::now()) / (addrs.len() - i) as u32;
            if stop.is_set() || left.is_zero() {
                break;
            }
            match TcpStream::connect_timeout(a, left) {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    keep_alive(&s);
                    let both = s.try_clone().and_then(|closer| {
                        stop.on_stop(move || {
                            let _ = closer.shutdown(Shutdown::Both);
                        });
                        let read = Sock::new(s, stop)?;
                        Ok((read.try_clone()?, read))
                    });
                    let (write, read) = both.map_err(|e| End::Lost(e.to_string()))?;
                    return Ok(Link { read: Box::new(read), write: Box::new(write) });
                }
                Err(e) => last = Some(e),
            }
        }
        Err(End::Lost(match last {
            Some(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                tf("Auf {} antwortet an Port {} kein VNC-Server (Verbindung abgelehnt).", "No VNC server answers on {} at port {} (connection refused).", &[host, &port])
            }
            Some(e) if e.kind() != std::io::ErrorKind::TimedOut => tf("{} ist an Port {} nicht erreichbar: {}", "{} is not reachable at port {}: {}", &[host, &port, &e.to_string()]),
            _ => tf("{} antwortet an Port {} nicht.", "{} does not respond at port {}.", &[host, &port]),
        }))
    }
}

// ---- Brücke ---------------------------------------------------------------------------

/// Wie die Verbindung zu Ende ging; das Erste zählt. Texte sind für den Benutzer.
#[derive(Clone, Debug, PartialEq)]
pub enum End {
    /// Der VNC-Server hat geschlossen
    Server,
    /// Die Ansicht hat geschlossen oder ist weg
    Page,
    /// Netz oder Server weg: ein neuer Versuch kann gelingen
    Lost(String),
    /// Abgelehnt oder falsch eingerichtet: ein neuer Versuch ändert nichts
    Failed(String),
}

struct Shared {
    token: String,
    /// `127.0.0.1:<port>`, genau so müssen `Host` und `Origin` lauten
    authority: String,
    route: Box<dyn Route>,
    stop: Stop,
    end: Mutex<Option<(End, Instant)>>,
    /// Die eine WebSocket-Verbindung ist vergeben
    claimed: AtomicBool,
    handlers: AtomicUsize,
    wake: fn(),
}

impl Shared {
    fn finish(&self, end: End) {
        let mut e = lock(&self.end);
        if e.is_none() && !self.stop.is_set() {
            *e = Some((end, Instant::now()));
            drop(e);
            (self.wake)();
        }
    }

    /// Wartet auf das Ende der Brücke oder auf `done`, höchstens `max`.
    fn wait(&self, max: Duration, done: impl Fn() -> bool) {
        let until = Instant::now() + max;
        while !self.stop.is_set() && !done() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Laufende Brücke einer Sitzung; mit ihr enden Listener, Verbindungen und Threads.
pub struct Bridge {
    url: String,
    shared: Arc<Shared>,
}

impl Bridge {
    /// `wait`: Frist bis zur WebSocket-Verbindung (`PAGE_TIMEOUT`). `wake` weckt die Oberfläche,
    /// wenn die Brücke endet.
    pub fn start(route: Box<dyn Route>, wait: Duration, wake: fn()) -> Result<Bridge, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let authority = format!("127.0.0.1:{}", listener.local_addr().map_err(|e| e.to_string())?.port());
        let token: String = rand::random::<[u8; 32]>().iter().map(|b| format!("{b:02x}")).collect();
        let shared = Arc::new(Shared {
            token,
            authority,
            route,
            stop: Stop::default(),
            end: Mutex::new(None),
            claimed: AtomicBool::new(false),
            handlers: AtomicUsize::new(0),
            wake,
        });
        let url = format!("http://{}/{}/", shared.authority, shared.token);
        let s = shared.clone();
        spawn("vnc-listen", move || listen(listener, s, wait))?;
        Ok(Bridge { url, shared })
    }

    /// Adresse der Seite. Enthält den Token: nie anzeigen, nie ins Log.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Wie die Verbindung zu Ende ging und wie lange das her ist; solange sie läuft `None`.
    pub fn end(&self) -> Option<(End, Duration)> {
        lock(&self.shared.end).as_ref().map(|(e, at)| (e.clone(), at.elapsed()))
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.shared.stop.trigger();
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new().name(name.into()).spawn(f).map(|_| ()).map_err(|e| e.to_string())
}

/// Nimmt Verbindungen an, bis die WebSocket-Verbindung steht. Der Listener fällt am Ende weg.
fn listen(listener: TcpListener, shared: Arc<Shared>, wait: Duration) {
    let until = Instant::now() + wait;
    while !shared.stop.is_set() && !shared.claimed.load(Ordering::SeqCst) {
        if Instant::now() >= until {
            shared.finish(End::Failed(t("Die VNC-Ansicht hat sich nicht gemeldet.", "The VNC view did not respond.").into()));
            shared.stop.trigger();
            return;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if shared.handlers.fetch_add(1, Ordering::SeqCst) >= MAX_HANDLERS {
                    shared.handlers.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let s = shared.clone();
                let started = spawn("vnc-http", move || {
                    serve(stream, &s);
                    s.handlers.fetch_sub(1, Ordering::SeqCst);
                });
                if started.is_err() {
                    shared.handlers.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

// ---- HTTP -----------------------------------------------------------------------------

struct Request {
    path: String,
    headers: HashMap<String, String>,
    /// Schon gelesene Bytes nach dem Kopf
    rest: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let until = Instant::now() + HTTP_TIMEOUT;
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 2048]);
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let left = until.saturating_duration_since(Instant::now());
        if buf.len() > MAX_HEADER || left.is_zero() {
            return None;
        }
        stream.set_read_timeout(Some(left)).ok()?;
        match stream.read(&mut chunk) {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => return None,
        }
    };
    let head = std::str::from_utf8(&buf[..end]).ok()?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path, version) = (first.next()?, first.next()?, first.next()?);
    if method != "GET" || version != "HTTP/1.1" || first.next().is_some() {
        return None;
    }
    let mut headers = HashMap::new();
    for l in lines {
        let (k, v) = l.split_once(':')?;
        // Doppelte Köpfe ließen sich verschieden auslegen, der Browser schickt keine
        if headers.insert(k.to_ascii_lowercase(), v.trim().to_string()).is_some() {
            return None;
        }
    }
    Some(Request { path: path.to_string(), headers, rest: buf[end + 4..].to_vec() })
}

fn respond(stream: &mut TcpStream, status: &str, extra: &str, body: &[u8]) {
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{extra}\r\n", body.len());
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    let _ = stream.write_all(&out);
    let _ = stream.shutdown(Shutdown::Both);
}

/// Vergleich ohne vorzeitigen Abbruch, damit die Antwortzeit nichts über den Token verrät.
pub(super) fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn serve(mut stream: TcpStream, shared: &Arc<Shared>) {
    // Unter Windows erbt die angenommene Verbindung den nicht blockierenden Modus des Listeners
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(HTTP_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let Some(req) = read_request(&mut stream) else { return respond(&mut stream, "400 Bad Request", "", b"") };
    let header = |k: &str| req.headers.get(k).map(String::as_str).unwrap_or("");
    if header("host") != shared.authority {
        return respond(&mut stream, "403 Forbidden", "", b"");
    }
    let path = req.path.strip_prefix('/').and_then(|p| p.split_once('/')).filter(|(token, _)| same(token, &shared.token)).map(|(_, p)| p);
    let Some(path) = path else { return respond(&mut stream, "404 Not Found", "", b"") };
    if path != "ws" {
        let Some((body, mime)) = super::assets::find(path) else { return respond(&mut stream, "404 Not Found", "", b"") };
        // Bilder: noVNC zeigt JPEG-Rechtecke und Mauszeiger über data:, sonst nichts von außen
        let csp = format!(
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src data: blob:; connect-src ws://{}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
            shared.authority
        );
        let extra = format!("Content-Type: {mime}\r\nContent-Security-Policy: {csp}\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\nCross-Origin-Opener-Policy: same-origin\r\n");
        return respond(&mut stream, "200 OK", &extra, body);
    }
    if header("origin") != format!("http://{}", shared.authority) {
        return respond(&mut stream, "403 Forbidden", "", b"");
    }
    let upgrade = header("upgrade").eq_ignore_ascii_case("websocket") && header("connection").split(',').any(|v| v.trim().eq_ignore_ascii_case("upgrade"));
    let accept = ws::accept_key(header("sec-websocket-key")).filter(|_| upgrade && header("sec-websocket-version") == "13");
    let Some(accept) = accept else { return respond(&mut stream, "400 Bad Request", "", b"") };
    if shared.claimed.swap(true, Ordering::SeqCst) {
        return respond(&mut stream, "409 Conflict", "", b"");
    }
    let hello = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
    if stream.write_all(hello.as_bytes()).is_err() {
        shared.finish(End::Page);
    } else {
        pump(stream, req.rest, shared);
    }
    shared.stop.trigger();
}

// ---- Durchreichen ---------------------------------------------------------------------

fn lost(e: &std::io::Error) -> End {
    use std::io::ErrorKind::*;
    End::Lost(match e.kind() {
        PermissionDenied => return End::Failed(e.to_string()),
        ConnectionReset | ConnectionAborted | BrokenPipe | NotConnected => t("Die Verbindung zum VNC-Server ist abgebrochen.", "The connection to the VNC server was lost.").into(),
        Other => e.to_string(),
        _ => tf("Die Verbindung zum VNC-Server ist abgebrochen: {}", "The connection to the VNC server was lost: {}", &[&e.to_string()]),
    })
}

/// Von der Ansicht zum VNC-Server, bis eine Seite aufhört. Die Gegenrichtung läuft in `download`.
fn pump(stream: TcpStream, rest: Vec<u8>, shared: &Arc<Shared>) {
    let socks = stream.try_clone().and_then(|closer| {
        shared.stop.on_stop(move || {
            let _ = closer.shutdown(Shutdown::Both);
        });
        let sock = Sock::new(stream, &shared.stop)?;
        Ok((sock.try_clone()?, sock))
    });
    let Ok((out, sock)) = socks else { return shared.finish(End::Page) };
    let out = Arc::new(Mutex::new(out));
    let mut reader = ws::Reader::new(std::io::Cursor::new(rest).chain(sock));
    let Link { read, mut write } = match shared.route.open(&shared.stop) {
        Ok(l) => l,
        Err(e) => {
            shared.finish(e);
            let _ = ws::write_close(&mut *lock(&out), ws::CLOSE_ERROR);
            // Auf den Abschied des Browsers warten, sonst verwirft er den Close-Rahmen
            let s = shared.clone();
            let timer = spawn("vnc-close", move || {
                s.wait(CLOSE_TIMEOUT, || false);
                s.stop.trigger();
            });
            while timer.is_ok() && reader.next(&mut |_| Ok(())).is_ok_and(|f| f != Frame::Close) {}
            return;
        }
    };
    let down = {
        let (shared, out) = (shared.clone(), out.clone());
        spawn("vnc-down", move || download(read, &out, &shared))
    };
    if let Err(e) = down {
        return shared.finish(End::Failed(e));
    }
    loop {
        match reader.next(&mut |d| write.write_all(d).and_then(|_| write.flush())) {
            Ok(Frame::Data | Frame::Pong) => {}
            Ok(Frame::Ping(d)) => {
                let _ = ws::write_pong(&mut *lock(&out), &d);
            }
            Ok(Frame::Close) => {
                // Abschied der Seite beantworten; nach unserem eigenen Close ist es schon die Antwort
                let ours = lock(&shared.end).is_some();
                if !ours {
                    let _ = ws::write_close(&mut *lock(&out), ws::CLOSE_NORMAL);
                }
                return shared.finish(End::Page);
            }
            Err(WsError::Gone) => return shared.finish(End::Page),
            Err(WsError::Protocol(code, what)) => {
                shared.finish(End::Failed(tf("Fehler in der VNC-Ansicht ({}).", "Error in the VNC view ({}).", &[what])));
                let _ = ws::write_close(&mut *lock(&out), code);
                return;
            }
            Err(WsError::Sink(e)) => {
                // Meist hat der Server geschlossen: das weiß der andere Thread gleich genauer
                shared.wait(Duration::from_millis(500), || lock(&shared.end).is_some());
                shared.finish(lost(&e));
                let _ = ws::write_close(&mut *lock(&out), ws::CLOSE_ERROR);
                return;
            }
        }
    }
}

/// Vom VNC-Server zur Ansicht.
fn download(mut read: Box<dyn Read + Send>, out: &Mutex<Sock>, shared: &Shared) {
    let mut buf = vec![0u8; 64 * 1024];
    let code = loop {
        match read.read(&mut buf) {
            Ok(0) => {
                shared.finish(End::Server);
                break ws::CLOSE_NORMAL;
            }
            Ok(n) => {
                if ws::write_binary(&mut *lock(out), &buf[..n]).is_err() {
                    shared.finish(End::Page);
                    return shared.stop.trigger();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                shared.finish(lost(&e));
                break ws::CLOSE_ERROR;
            }
        }
    };
    let _ = ws::write_close(&mut *lock(out), code);
    shared.wait(CLOSE_TIMEOUT, || false);
    shared.stop.trigger();
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::ws::client_frame;
    use super::*;
    use std::sync::mpsc;

    fn no_wake() {}

    /// Nachgebauter Server: nimmt Verbindungen an und gibt sie dem Test.
    fn server() -> (u16, mpsc::Receiver<TcpStream>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((s, _)) = l.accept() {
                s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                if tx.send(s).is_err() {
                    return;
                }
            }
        });
        (port, rx)
    }

    /// Ein still weggefallener Server fällt auf, ohne dass jemand etwas tut
    #[test]
    fn server_connection_sends_keepalives() {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::*;
        let (port, _rx) = server();
        let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let get = |level: i32, name: i32| {
            let (mut v, mut len) = (0u32, 4i32);
            // SAFETY: lebender Socket, die Option schreibt höchstens vier Bytes
            assert_eq!(unsafe { getsockopt(s.as_raw_socket() as SOCKET, level, name, (&mut v as *mut u32).cast(), &mut len) }, 0);
            v
        };
        assert_eq!(get(SOL_SOCKET as i32, SO_KEEPALIVE as i32), 0);
        keep_alive(&s);
        assert_ne!(get(SOL_SOCKET as i32, SO_KEEPALIVE as i32), 0);
        assert_eq!((get(IPPROTO_TCP, TCP_KEEPIDLE as i32), get(IPPROTO_TCP, TCP_KEEPINTVL)), (30, 5));
    }

    fn bridge(port: u16) -> Bridge {
        Bridge::start(Box::new(TcpRoute { host: "127.0.0.1".into(), port }), Duration::from_secs(10), no_wake).unwrap()
    }

    /// Host:Port und Pfad der Seite
    fn parts(b: &Bridge) -> (String, String) {
        let (host, path) = b.url().strip_prefix("http://").unwrap().split_once('/').unwrap();
        (host.to_string(), format!("/{path}"))
    }

    fn send(host: &str, req: &str) -> TcpStream {
        let mut s = TcpStream::connect(host).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        s
    }

    fn head(s: &mut TcpStream) -> String {
        let (mut v, mut b) = (Vec::new(), [0u8; 1]);
        while !v.ends_with(b"\r\n\r\n") {
            match s.read(&mut b) {
                Ok(1) => v.push(b[0]),
                _ => break,
            }
        }
        String::from_utf8(v).unwrap()
    }

    fn get(host: &str, path: &str, host_header: &str) -> (String, Vec<u8>) {
        let mut s = send(host, &format!("GET {path} HTTP/1.1\r\nHost: {host_header}\r\n\r\n"));
        let h = head(&mut s);
        let mut body = Vec::new();
        let _ = s.read_to_end(&mut body);
        (h, body)
    }

    fn ws_request(path: &str, host: &str, origin: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nUpgrade: websocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n")
    }

    pub fn open_ws(b: &Bridge) -> TcpStream {
        let (host, path) = parts(b);
        let mut s = send(&host, &ws_request(&format!("{path}ws"), &host, &format!("http://{host}")));
        let h = head(&mut s);
        assert!(h.starts_with("HTTP/1.1 101 ") && h.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{h}");
        s
    }

    /// Ein Rahmen der Brücke: (Opcode, Nutzdaten)
    pub fn frame(s: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut h = [0u8; 2];
        s.read_exact(&mut h).unwrap();
        assert_eq!(h[0] & 0xf0, 0x80, "ganze Rahmen ohne Erweiterung");
        assert_eq!(h[1] & 0x80, 0, "Server maskiert nie");
        let len = match h[1] {
            126 => {
                let mut b = [0u8; 2];
                s.read_exact(&mut b).unwrap();
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                s.read_exact(&mut b).unwrap();
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut d = vec![0; len];
        s.read_exact(&mut d).unwrap();
        (h[0] & 0x0f, d)
    }

    pub fn wait_end(b: &Bridge) -> End {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some((e, _)) = b.end() {
                return e;
            }
            assert!(Instant::now() < until, "Brücke endet nicht");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Alle Threads der Brücke sind weg: keiner hält ihren Zustand mehr.
    pub fn assert_threads_gone(b: Bridge) {
        let weak = Arc::downgrade(&b.shared);
        drop(b);
        let until = Instant::now() + Duration::from_secs(3);
        while weak.upgrade().is_some() {
            assert!(Instant::now() < until, "Threads der Brücke laufen weiter");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn page_and_files_with_strict_headers() {
        let b = bridge(1);
        let (host, path) = parts(&b);
        assert!(path.len() >= 34, "mindestens 128 Bit Token");
        let (h, body) = get(&host, &path, &host);
        assert!(h.starts_with("HTTP/1.1 200 ") && h.contains("Content-Type: text/html"), "{h}");
        assert!(h.contains("default-src 'none'") && h.contains(&format!("connect-src ws://{host};")) && h.contains("no-referrer") && h.contains("nosniff"));
        assert!(!h.to_ascii_lowercase().contains("access-control"), "kein CORS");
        assert!(String::from_utf8(body).unwrap().contains("vnc.js"));
        let (h, body) = get(&host, &format!("{path}novnc/core/rfb.js"), &host);
        assert!(h.contains("Content-Type: text/javascript"));
        assert!(body == include_bytes!("../../vendor/novnc/core/rfb.js"), "rfb.js unverändert");
        assert_ne!(parts(&bridge(1)).1, path, "je Sitzung ein anderer Token");
        assert_threads_gone(b);
    }

    #[test]
    fn wrong_token_host_or_origin_is_refused() {
        let (port, conns) = server();
        let b = bridge(port);
        let (host, path) = parts(&b);
        let wrong = format!("/{}/", "0".repeat(64));
        for p in [wrong.as_str(), "/", "/vnc.js", &format!("{wrong}ws"), &format!("{path}nix.js")] {
            assert!(get(&host, p, &host).0.starts_with("HTTP/1.1 404 "), "{p}");
        }
        for h in ["localhost", "evil.example", "127.0.0.1", ""] {
            assert!(get(&host, &path, h).0.starts_with("HTTP/1.1 403 "), "Host {h}");
        }
        let origin = format!("http://{host}");
        for (p, h, o, want) in [
            (format!("{wrong}ws"), host.as_str(), origin.as_str(), "404"),
            (format!("{path}ws"), "evil.example", origin.as_str(), "403"),
            (format!("{path}ws"), host.as_str(), "http://evil.example", "403"),
            (format!("{path}ws"), host.as_str(), "null", "403"),
        ] {
            let got = head(&mut send(&host, &ws_request(&p, h, o)));
            assert!(got.starts_with(&format!("HTTP/1.1 {want} ")), "{p} {h} {o}: {got}");
        }
        let post = head(&mut send(&host, &format!("POST {path} HTTP/1.1\r\nHost: {host}\r\n\r\n")));
        assert!(post.starts_with("HTTP/1.1 400 "));
        // Nichts davon hat die eine Verbindung verbraucht oder den Server erreicht
        assert!(conns.try_recv().is_err());
        open_ws(&b);
        conns.recv_timeout(Duration::from_secs(5)).expect("Server erreicht");
    }

    #[test]
    fn bytes_pass_both_ways() {
        let (port, conns) = server();
        let b = bridge(port);
        let mut ws = open_ws(&b);
        let mut srv = conns.recv_timeout(Duration::from_secs(5)).unwrap();
        srv.write_all(b"RFB 003.008\n").unwrap();
        assert_eq!(frame(&mut ws), (2, b"RFB 003.008\n".to_vec()));
        ws.write_all(&client_frame(0x82, b"RFB 003.008\n")).unwrap();
        let mut got = [0u8; 12];
        srv.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"RFB 003.008\n");
        ws.write_all(&client_frame(0x89, b"lebst du")).unwrap();
        assert_eq!(frame(&mut ws), (10, b"lebst du".to_vec()));
        assert_threads_gone(b);
        assert_eq!(srv.read(&mut got).unwrap_or(0), 0, "Server getrennt");
    }

    /// Ein volles Bild (33 MB) zur Ansicht und gleichzeitig viel Text zurück.
    #[test]
    fn large_transfers_stay_intact() {
        let (port, conns) = server();
        let b = bridge(port);
        let mut ws = open_ws(&b);
        let mut srv = conns.recv_timeout(Duration::from_secs(5)).unwrap();
        let pattern = |n: usize| -> Vec<u8> { (0..n).map(|i| (i.wrapping_mul(31) >> 3) as u8).collect() };
        let image = pattern(3840 * 2160 * 4);
        let text = pattern(3_000_000);
        let (mut ws_w, mut srv_w) = (ws.try_clone().unwrap(), srv.try_clone().unwrap());
        let (img, txt) = (image.clone(), text.clone());
        let a = std::thread::spawn(move || srv_w.write_all(&img).unwrap());
        let c = std::thread::spawn(move || {
            let (x, y) = txt.split_at(1_000_000);
            ws_w.write_all(&client_frame(0x02, x)).unwrap();
            ws_w.write_all(&client_frame(0x80, y)).unwrap();
        });
        let d = std::thread::spawn(move || {
            let mut v = vec![0; 3_000_000];
            srv.read_exact(&mut v).unwrap();
            (v, srv)
        });
        let mut got = Vec::with_capacity(image.len());
        while got.len() < image.len() {
            let (op, d) = frame(&mut ws);
            assert_eq!(op, 2);
            got.extend(d);
        }
        assert!(got == image, "Bild unverändert");
        assert!(d.join().unwrap().0 == text, "Text unverändert");
        a.join().unwrap();
        c.join().unwrap();
    }

    #[test]
    fn only_one_websocket_then_listener_is_gone() {
        let (port, conns) = server();
        let b = bridge(port);
        let (host, path) = parts(&b);
        let _ws = open_ws(&b);
        let _srv = conns.recv_timeout(Duration::from_secs(5)).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        // Bis der Listener zu ist, gibt es höchstens eine Absage
        while let Ok(mut s) = TcpStream::connect_timeout(&host.parse().unwrap(), Duration::from_millis(300)) {
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = s.write_all(ws_request(&format!("{path}ws"), &host, &format!("http://{host}")).as_bytes());
            assert!(!head(&mut s).starts_with("HTTP/1.1 101 "), "zweite Verbindung");
            assert!(Instant::now() < until, "Listener bleibt offen");
        }
        assert!(conns.try_recv().is_err(), "nur eine Verbindung zum Server");
    }

    #[test]
    fn server_gone_ends_cleanly() {
        let (port, conns) = server();
        let b = bridge(port);
        let mut ws = open_ws(&b);
        let mut srv = conns.recv_timeout(Duration::from_secs(5)).unwrap();
        srv.write_all(b"noch da").unwrap();
        drop(srv);
        assert_eq!(frame(&mut ws), (2, b"noch da".to_vec()));
        assert_eq!(frame(&mut ws), (8, 1000u16.to_be_bytes().to_vec()));
        assert_eq!(wait_end(&b), End::Server);
        ws.write_all(&client_frame(0x88, &1000u16.to_be_bytes())).unwrap();
        assert_eq!(ws.read(&mut [0u8; 8]).unwrap_or(0), 0);
        assert_eq!(wait_end(&b), End::Server, "das erste Ende zählt");
        assert_threads_gone(b);
    }

    #[test]
    fn unreachable_server_is_explained() {
        // Port eines gerade geschlossenen Listeners: dort antwortet niemand
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let b = bridge(port);
        let mut ws = open_ws(&b);
        assert_eq!(frame(&mut ws), (8, 1011u16.to_be_bytes().to_vec()));
        let End::Lost(text) = wait_end(&b) else { panic!("Grund erwartet") };
        assert!(text.contains("127.0.0.1") && text.contains(&port.to_string()), "{text}");
        assert_threads_gone(b);
    }

    #[test]
    fn page_leaving_disconnects_the_server() {
        let (port, conns) = server();
        for polite in [true, false] {
            let b = bridge(port);
            let mut ws = open_ws(&b);
            let mut srv = conns.recv_timeout(Duration::from_secs(5)).unwrap();
            if polite {
                ws.write_all(&client_frame(0x88, &1000u16.to_be_bytes())).unwrap();
                assert_eq!(frame(&mut ws).0, 8);
            } else {
                drop(ws);
            }
            assert_eq!(wait_end(&b), End::Page);
            assert_eq!(srv.read(&mut [0u8; 8]).unwrap_or(0), 0);
        }
    }

    #[test]
    fn bad_frame_closes_with_protocol_error() {
        let (port, _conns) = server();
        let b = bridge(port);
        let mut ws = open_ws(&b);
        // Nur der Kopf (ohne Maske, schon das ist der Fehler): ein ungelesenes Byte dahinter machte aus
        // dem Schließen unter Windows manchmal einen Abbruch, der den Close-Rahmen verschluckt
        ws.write_all(&[0x82, 0x01]).unwrap();
        assert_eq!(frame(&mut ws), (8, 1002u16.to_be_bytes().to_vec()));
        assert!(matches!(wait_end(&b), End::Failed(_)));
    }

    #[test]
    fn gives_up_when_no_page_comes() {
        let b = Bridge::start(Box::new(TcpRoute { host: "127.0.0.1".into(), port: 1 }), Duration::from_millis(50), no_wake).unwrap();
        assert!(matches!(wait_end(&b), End::Failed(_)));
        std::thread::sleep(Duration::from_millis(50));
        assert!(TcpStream::connect_timeout(&parts(&b).0.parse().unwrap(), Duration::from_millis(500)).is_err(), "Listener zu");
        assert_threads_gone(b);
    }

    type Chunk = Result<Vec<u8>, std::io::Error>;

    /// Ein anderer Weg als TCP (wie `ssh.exe`): blockierendes Lesen endet über `on_stop`, ein
    /// eigener Fehlertext kommt unverändert an.
    #[test]
    fn other_routes_fit_in() {
        struct Pipe(Mutex<Option<(mpsc::Sender<Chunk>, mpsc::Receiver<Chunk>)>>);
        struct PipeRead(mpsc::Receiver<Chunk>);
        impl Read for PipeRead {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                match self.0.recv() {
                    Ok(Ok(d)) => {
                        b[..d.len()].copy_from_slice(&d);
                        Ok(d.len())
                    }
                    Ok(Err(e)) => Err(e),
                    Err(_) => Ok(0),
                }
            }
        }
        impl Route for Pipe {
            fn open(&self, stop: &Stop) -> Result<Link, End> {
                let (tx, rx) = lock(&self.0).take().unwrap();
                stop.on_stop(move || drop(tx));
                Ok(Link { read: Box::new(PipeRead(rx)), write: Box::new(std::io::sink()) })
            }
        }
        for fail in 0..3 {
            let (tx, rx) = mpsc::channel();
            let b = Bridge::start(Box::new(Pipe(Mutex::new(Some((tx.clone(), rx))))), Duration::from_secs(10), no_wake).unwrap();
            let mut ws = open_ws(&b);
            tx.send(Ok(b"hallo".to_vec())).unwrap();
            assert_eq!(frame(&mut ws), (2, b"hallo".to_vec()));
            let text = "Grund".to_string();
            if fail == 1 {
                tx.send(Err(std::io::Error::other(text))).unwrap();
                assert_eq!(wait_end(&b), End::Lost("Grund".into()));
            } else if fail == 2 {
                tx.send(Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, text))).unwrap();
                assert_eq!(wait_end(&b), End::Failed("Grund".into()));
            }
            drop(tx);
            assert_threads_gone(b);
        }
    }
}
