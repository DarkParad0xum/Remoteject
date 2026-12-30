//! The remote session: one thread per connection, driven by commands from the window.

use crate::files::{list_local, FileEntry};
use crate::ftp::{Ftp, FtpOptions, TlsMode};
use crate::i18n::{tr, trf};
use crate::sftp::{join, parent, Sftp, SftpOptions};
use crate::sites::{ConnType, Site};
use std::path::{Path, PathBuf};
use crate::sshkeys::known_hosts::HostKey;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogKind {
    Info,
    Command,
    Reply,
    Error,
    Success,
}

pub type Logger = Arc<dyn Fn(LogKind, String) + Send + Sync>;

#[derive(Clone, Default)]
pub struct Abort(Arc<AtomicBool>, Arc<AtomicBool>);

impl Abort {
    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::Relaxed) || self.1.load(Ordering::Relaxed)
    }
    /// Sitzung zu Ende: bleibt gesetzt, auch wenn der nächste Auftrag `clear` ruft.
    pub fn stop(&self) {
        self.1.store(true, Ordering::Relaxed)
    }
    pub fn set(&self) {
        self.0.store(true, Ordering::Relaxed)
    }
    pub fn clear(&self) {
        self.0.store(false, Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub enum RemoteError {
    Io(std::io::Error),
    Server(String),
    Login(String),
    Untrusted(String),
    Closed,
    Aborted,
    Other(String),
}

impl From<std::io::Error> for RemoteError {
    fn from(e: std::io::Error) -> Self {
        RemoteError::Io(e)
    }
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoteError::Io(e) => write!(f, "{e}"),
            RemoteError::Server(s) | RemoteError::Login(s) | RemoteError::Other(s) => write!(f, "{s}"),
            RemoteError::Untrusted(s) => write!(f, "{s}"),
            RemoteError::Closed => f.write_str(&tr("Connection closed")),
            RemoteError::Aborted => f.write_str(&tr("Transfer aborted")),
        }
    }
}

/// A server certificate or host key the person hasn't accepted yet.
#[derive(Clone, Debug)]
pub struct TrustRequest {
    pub host: String,
    pub fingerprint: String,
    pub reason: String,
    /// Der Hostschlüssel bei SFTP, `None` bei einem Zertifikat.
    pub host_key: Option<HostKey>,
}

/// Womit eine SFTP-Verbindung den Hostschlüssel prüft.
#[derive(Clone, Debug, Default)]
pub struct SshTrust {
    /// eigene `known_hosts`
    pub known: PathBuf,
    /// Fingerabdrücke aus der Zeit vor `known_hosts`. Trifft einer zu, kommt der ganze Schlüssel
    /// nach `learned`, und das Programm schreibt ihn in die Datei.
    pub old: Vec<String>,
    /// "Einmal annehmen", bis zum Programmende
    pub once: Vec<String>,
    pub learned: Arc<Mutex<Vec<HostKey>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Download,
    Upload,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: u64,
    pub dir: Direction,
    pub local: PathBuf,
    pub remote: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct TransferPrefs {
    /// 0 auto, 1 binary, 2 ascii
    pub mode: u8,
    pub ascii_exts: Vec<String>,
    /// Regeln für vorhandene Dateien dieser Richtung (exists.rs).
    pub exists: crate::exists::DirRules,
    pub limit_down: u64,
    pub limit_up: u64,
    /// Filename case for targets: 0 keep, 1 lower, 2 upper.
    pub case: u8,
    pub check_space: bool,
    /// Gültige Skip-Liste (global und Seite zusammen), leer = nichts überspringen.
    pub skip: Vec<crate::skip::SkipRule>,
    /// Smart-Modus: bei "Automatisch" binäre Inhalte trotz Textendung binär hochladen.
    pub smart: bool,
    /// Verlinkten Ordnern folgen.
    pub follow_links: bool,
    /// Nach einem Upload-Fehler selbst angelegte, leere Ordner wieder entfernen.
    pub rm_empty: bool,
}

/// Name vom Server als sicherer Windows-Dateiname: Pfadtrenner, Laufwerks- und Streamzeichen
/// (`\ / :`), die übrigen unter Windows verbotenen Zeichen und Steuerzeichen werden zu `_`,
/// ebenso Punkte und Leerzeichen am Ende (Windows würde sie abschneiden). Gerätenamen wie
/// NUL bekommen ein `_` davor. So bleibt jeder Download im gewählten Zielordner.
pub fn local_name(name: &str) -> String {
    let mut out: Vec<char> = name.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    for c in out.iter_mut().rev() {
        if *c != '.' && *c != ' ' {
            break;
        }
        *c = '_';
    }
    let mut s: String = out.into_iter().collect();
    if s.is_empty() {
        s.push('_');
    }
    let stem = s.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let stem = stem.trim_end();
    // COM1 bis LPT9 auch mit hochgestellter Ziffer
    let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| c.is_ascii_digit() || "¹²³".contains(c)));
    let device = port || matches!(stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$");
    if device {
        s.insert(0, '_');
    }
    s
}

pub fn convert_case(name: &str, mode: u8) -> String {
    match mode {
        1 => name.to_lowercase(),
        2 => name.to_uppercase(),
        _ => name.to_string(),
    }
}

#[derive(Clone, Debug)]
pub struct ConnectSpec {
    pub site: Site,
    pub timeout: u64,
    pub retries: u32,
    pub retry_delay: u64,
    pub keepalive: u64,
    /// Keep alive command (NOOP, PWD, ...) and minutes after which to stop (0 = never).
    pub ka_cmd: String,
    pub ka_stop: u64,
    pub passive_default: bool,
    pub tweaks: crate::ftp::Tweaks,
    /// Ordner-Cache: an, Ablaufzeit, bei Übertragung neu laden.
    pub cache_on: bool,
    pub cache_expire: Option<Duration>,
    pub cache_refresh: bool,
    /// SFTP: Verfahren und Kompression (Einstellungen bzw. Seite > SFTP).
    pub sftp_algos: crate::algos::Algos,
    pub sftp_compress_not_lan: bool,
    /// SFTP ohne Schlüsseldatei und Passwort: diese Schlüssel probieren
    pub sftp_default_keys: Vec<PathBuf>,
    pub email: String,
    pub trusted: Vec<String>,
    pub ssh_trust: SshTrust,
}

/// Messages between the two sessions of a server-to-server (FXP) transfer.
pub enum FxpMsg {
    /// Destination's PASV address as "h1,h2,h3,h4,p1,p2".
    Addr(String),
    PortOk,
    StorStarted,
    Done(Result<(), String>),
}

pub enum Cmd {
    Connect(ConnectSpec),
    /// Zielseite von FXP: PASV oder PORT (`pasv`), dann STOR. `secure`: Datenkanal mit TLS.
    FxpDest { path: String, pasv: bool, secure: bool, to_src: Sender<FxpMsg>, from_src: Receiver<FxpMsg> },
    /// Quellseite von FXP: PASV oder PORT (`pasv`), dann RETR, sobald das Ziel STOR gestartet hat.
    FxpSource { id: u64, path: String, name: String, pasv: bool, secure: bool, to_dest: Sender<FxpMsg>, from_dest: Receiver<FxpMsg> },
    /// List a folder tree (for FXP of folders): replies with Event::Tree.
    Tree { id: u64, path: String, follow_links: bool },
    /// Ordner rekursiv durchgehen (Speicherplatz, Serverdateisuche): je Ordner Event::ScanDir,
    /// am Ende Event::ScanDone. `depth` 0 = unbegrenzt.
    Scan { id: u64, roots: Vec<String>, depth: u32, follow_links: bool },
    /// Kontextmenü > In Warteschlange aufnehmen: eine Operation auf einem absoluten Pfad;
    /// meldet sich wie eine Übertragung mit Event::JobDone.
    Op { id: u64, path: String, op: QueueOp },
    MkdirPath(String),
    Disconnect,
    Refresh,
    Cd(String),
    CdUp,
    Mkdir(String),
    /// Leere Datei im aktuellen Ordner anlegen, eine vorhandene bleibt.
    NewFile(String),
    Delete(Vec<FileEntry>),
    Rename(String, String),
    /// Einträge des aktuellen Ordners in einen anderen Ordner verschieben (RNFR/RNTO).
    Move(Vec<String>, String),
    Chmod(Vec<String>, u32),
    /// CHMOD-Dialog mit "Unterordner einbeziehen": (Name, ist Ordner, ist Link), Modus, und ob
    /// Dateien bzw. Ordner geändert werden.
    /// CHMOD mit eigenen Rechten für Dateien (`mode`) und Ordner (`dir_mode`). `set_mode` false:
    /// nur Besitzer/Gruppe (`uid`/`gid`, nur SFTP) ändern, die Rechte bleiben je Eintrag wie sie sind.
    ChmodTree { items: Vec<(String, bool, bool)>, mode: u32, dir_mode: u32, recurse: bool, files: bool, dirs: bool, set_mode: bool, uid: Option<u32>, gid: Option<u32> },
    /// Benutzer und Gruppen des Servers, nur SFTP. Antwort über `done`.
    Accounts { done: Sender<crate::sftp::Accounts> },
    Raw(String),
    Job(Job, TransferPrefs),
    /// Ziehen in den Explorer: Einträge aus `cwd` nach `dest` holen, Antwort über `done`
    /// (nicht über die Ereignisse, die Oberfläche wartet währenddessen in Windows).
    Fetch { cwd: String, items: Vec<(String, bool)>, dest: PathBuf, limit: u64, done: Sender<Result<Vec<PathBuf>, String>> },
}

/// Angaben für die Rückfrage "Datei existiert" (FrmExists).
pub struct ExistsInfo {
    pub name: String,
    pub src: String,
    pub dst: String,
    pub src_size: u64,
    pub dst_size: u64,
    pub src_date: Option<chrono::NaiveDateTime>,
    pub dst_date: Option<chrono::NaiveDateTime>,
}

pub enum Event {
    /// Ziel existiert, Regel sagt "Nachfragen": Antwort (Aktion, für alle) über `reply`.
    ExistsAsk { id: u64, info: Box<ExistsInfo>, reply: Sender<(crate::exists::Act, bool)> },
    Log(LogKind, String),
    Connected { cwd: String },
    ConnectFailed(String),
    Trust(TrustRequest),
    Disconnected,
    Listing { cwd: String, entries: Vec<FileEntry>, raw: String },
    Error(String),
    JobStart { id: u64 },
    Progress { id: u64, file: String, done: u64, total: u64 },
    JobDone { id: u64, ok: bool, msg: String },
    /// Datei wegen "existiert bereits: überspringen" ausgelassen (für das Übertragungsprotokoll).
    Skipped { id: u64, src: String, dst: String },
    Busy(bool),
    /// Files (relative path, size) and folders (relative path) under a folder.
    Tree { id: u64, files: Vec<(String, u64)>, dirs: Vec<String> },
    ScanDir { id: u64, path: String, entries: Vec<FileEntry> },
    ScanDone { id: u64, ok: bool, msg: String },
}

#[derive(Clone)]
struct Emit {
    tx: Sender<Event>,
    ctx: egui::Context,
}

impl Emit {
    fn send(&self, e: Event) {
        let _ = self.tx.send(e);
        self.ctx.request_repaint();
    }
}

pub struct SessionHandle {
    pub tx: Sender<Cmd>,
    pub rx: Receiver<Event>,
    pub abort: Abort,
}

pub fn spawn(ctx: egui::Context) -> SessionHandle {
    let (ctx_tx, ctx_rx) = channel::<Cmd>();
    let (ev_tx, ev_rx) = channel::<Event>();
    let abort = Abort::default();
    let a2 = abort.clone();
    let emit = Emit { tx: ev_tx, ctx };
    std::thread::Builder::new()
        .name("session".into())
        .spawn(move || Worker::new(emit, a2).run(ctx_rx))
        .expect("session thread");
    SessionHandle { tx: ctx_tx, rx: ev_rx, abort }
}

enum Proto {
    Ftp(Ftp),
    Sftp(Sftp),
    Dav(crate::dav::Dav),
}

/// Meldung für Befehle, die es bei WebDAV nicht gibt (Raw, SITE, CHMOD).
fn dav_unsupported() -> RemoteError {
    RemoteError::Other(tr("Not supported for WebDAV"))
}

impl Proto {
    fn cwd(&self) -> String {
        match self {
            Proto::Ftp(f) => f.cwd.clone(),
            Proto::Sftp(s) => s.cwd.clone(),
            Proto::Dav(d) => d.cwd.clone(),
        }
    }
    fn cd(&mut self, p: &str) -> Result<String, RemoteError> {
        match self {
            Proto::Ftp(f) => f.cd(p),
            Proto::Sftp(s) => s.cd(p),
            Proto::Dav(d) => d.cd(p),
        }
    }
    fn cdup(&mut self) -> Result<String, RemoteError> {
        match self {
            Proto::Ftp(f) => f.cdup(),
            Proto::Sftp(s) => s.cdup(),
            Proto::Dav(d) => d.cdup(),
        }
    }
    fn list(&mut self) -> Result<Vec<FileEntry>, RemoteError> {
        match self {
            Proto::Ftp(f) => f.list(),
            Proto::Sftp(s) => s.list(),
            Proto::Dav(d) => d.list(),
        }
    }
    fn list_path(&mut self, path: &str) -> Result<Vec<FileEntry>, RemoteError> {
        match self {
            Proto::Ftp(f) => {
                let back = f.cwd.clone();
                f.cd(path)?;
                let r = f.list();
                let _ = f.cd(&back);
                r
            }
            Proto::Sftp(s) => s.list_path(path),
            Proto::Dav(d) => d.list_path(path),
        }
    }
    fn raw_listing(&self) -> String {
        match self {
            Proto::Ftp(f) => f.last_raw_listing.clone(),
            Proto::Sftp(_) => String::new(),
            Proto::Dav(d) => d.raw_listing(),
        }
    }
    fn size(&mut self, p: &str) -> Option<u64> {
        match self {
            Proto::Ftp(f) => f.size(p),
            Proto::Sftp(s) => s.size(p),
            Proto::Dav(d) => d.size(p),
        }
    }
    fn mkdir(&mut self, p: &str) -> Result<(), RemoteError> {
        match self {
            Proto::Ftp(f) => f.mkdir(p),
            Proto::Sftp(s) => s.mkdir(p),
            Proto::Dav(d) => d.mkdir(p),
        }
    }
    fn rmdir(&mut self, p: &str) -> Result<(), RemoteError> {
        match self {
            Proto::Ftp(f) => f.rmdir(p),
            Proto::Sftp(s) => s.rmdir(p),
            Proto::Dav(d) => d.delete(p, true),
        }
    }
    fn delete(&mut self, p: &str) -> Result<(), RemoteError> {
        match self {
            Proto::Ftp(f) => f.delete(p),
            Proto::Sftp(s) => s.delete(p),
            Proto::Dav(d) => d.delete(p, false),
        }
    }
    fn rename(&mut self, a: &str, b: &str) -> Result<(), RemoteError> {
        match self {
            Proto::Ftp(f) => f.rename(a, b),
            Proto::Sftp(s) => s.rename(a, b),
            Proto::Dav(d) => d.rename(a, b),
        }
    }
    fn chmod(&mut self, p: &str, m: u32) -> Result<(), RemoteError> {
        match self {
            Proto::Ftp(f) => f.chmod(p, m),
            Proto::Sftp(s) => s.chmod(p, m),
            Proto::Dav(_) => Err(dav_unsupported()),
        }
    }
    fn chown(&mut self, p: &str, uid: Option<u32>, gid: Option<u32>) -> Result<(), RemoteError> {
        match self {
            Proto::Sftp(s) => s.chown(p, uid, gid),
            _ if uid.is_none() && gid.is_none() => Ok(()),
            _ => Err(RemoteError::Other(tr("Owner and group can only be changed with SFTP"))),
        }
    }
    fn noop(&mut self) -> Result<(), RemoteError> {
        match self {
            Proto::Ftp(f) => f.noop(),
            Proto::Sftp(s) => s.noop(),
            // HTTP braucht kein Keep-Alive
            Proto::Dav(_) => Ok(()),
        }
    }
    fn quit(self) {
        match self {
            Proto::Ftp(f) => f.quit(),
            Proto::Sftp(s) => s.quit(),
            Proto::Dav(_) => {}
        }
    }
}

/// Ordner-Cache (Einstellungen > Verbindung > Ordner-Cache, Seite > Optionen): Listen bereits
/// besuchter Ordner, auf Wunsch mit Ablaufzeit.
pub struct DirCache {
    on: bool,
    expire: Option<Duration>,
    /// Zielordner eines Uploads verwerfen ("Bei Übertragung neu laden").
    pub refresh_on_xfer: bool,
    map: std::collections::HashMap<String, (Instant, Vec<FileEntry>, String)>,
}

impl DirCache {
    pub fn new(on: bool, expire: Option<Duration>) -> DirCache {
        DirCache { on, expire, refresh_on_xfer: false, map: Default::default() }
    }

    pub fn get(&self, path: &str, now: Instant) -> Option<(Vec<FileEntry>, String)> {
        if !self.on {
            return None;
        }
        let (t, e, raw) = self.map.get(path)?;
        if self.expire.is_some_and(|d| now.saturating_duration_since(*t) > d) {
            return None;
        }
        Some((e.clone(), raw.clone()))
    }

    pub fn put(&mut self, path: &str, entries: Vec<FileEntry>, raw: String, now: Instant) {
        if self.on {
            self.map.insert(path.to_string(), (now, entries, raw));
        }
    }

    pub fn invalidate(&mut self, path: &str) {
        self.map.remove(path);
    }
}

struct Worker {
    cache: DirCache,
    emit: Emit,
    abort: Abort,
    proto: Option<Proto>,
    keepalive: u64,
    ka_cmd: String,
    ka_stop: u64,
    last_activity: Instant,
    last_user: Instant,
    log: Logger,
    /// "Für alle" aus der Rückfrage, gilt bis zum Ende des Auftrags.
    ask_all: Option<crate::exists::Act>,
}

/// Sieht der Anfang einer Datei binär aus (Nullbyte in den ersten 8 KB)?
pub fn looks_binary(head: &[u8]) -> bool {
    head.iter().take(8192).any(|b| *b == 0)
}

fn file_looks_binary(p: &Path) -> bool {
    use std::io::Read;
    let mut buf = [0u8; 8192];
    std::fs::File::open(p).and_then(|mut f| f.read(&mut buf)).map(|n| looks_binary(&buf[..n])).unwrap_or(false)
}

/// Verlinkten Ordner auslassen ("Symbolischen Links folgen" aus)?
/// Operation als Eintrag der Warteschlange (Kontextmenü > In Warteschlange aufnehmen).
#[derive(Clone, Debug, PartialEq)]
pub enum QueueOp {
    Delete { is_dir: bool },
    /// Neuer vollständiger Pfad.
    Rename(String),
    /// Zielordner.
    Move(String),
    Chmod(u32),
    Raw(String),
}

impl QueueOp {
    /// Für die Warteschlangendatei.
    pub fn encode(&self) -> String {
        match self {
            QueueOp::Delete { is_dir: false } => "del".into(),
            QueueOp::Delete { is_dir: true } => "deldir".into(),
            QueueOp::Rename(p) => format!("ren:{p}"),
            QueueOp::Move(p) => format!("mov:{p}"),
            QueueOp::Chmod(m) => format!("chmod:{m:o}"),
            QueueOp::Raw(c) => format!("raw:{c}"),
        }
    }

    pub fn decode(s: &str) -> Option<QueueOp> {
        Some(match s.split_once(':') {
            None if s == "del" => QueueOp::Delete { is_dir: false },
            None if s == "deldir" => QueueOp::Delete { is_dir: true },
            Some(("ren", p)) => QueueOp::Rename(p.into()),
            Some(("mov", p)) => QueueOp::Move(p.into()),
            Some(("chmod", m)) => QueueOp::Chmod(u32::from_str_radix(m, 8).ok()?),
            Some(("raw", c)) => QueueOp::Raw(c.into()),
            _ => return None,
        })
    }

    /// Kurzbeschreibung für die Spalte "Ziel" der Warteschlange.
    pub fn label(&self) -> String {
        match self {
            QueueOp::Delete { .. } => tr("Delete"),
            QueueOp::Rename(p) => format!("{} {}", tr("Rename"), p.rsplit('/').next().unwrap_or(p)),
            QueueOp::Move(p) => format!("{} {p}", tr("Move")),
            QueueOp::Chmod(m) => format!("CHMOD {m:o}"),
            QueueOp::Raw(c) => c.clone(),
        }
    }
}

/// Datum über MDTM bzw. SFTP-Metadaten.
impl Proto {
    fn mdtm(&mut self, p: &str) -> Option<chrono::NaiveDateTime> {
        match self {
            Proto::Ftp(f) => f.mdtm(p),
            Proto::Sftp(s) => s.mdtm(p),
            Proto::Dav(d) => d.mdtm(p),
        }
    }
}

impl Worker {
    /// Regel anwenden; bei "Nachfragen" die Oberfläche fragen und warten (Abbruch beachtet).
    fn exists_action(&mut self, id: u64, rules: &crate::exists::DirRules, info: ExistsInfo) -> crate::exists::Act {
        use crate::exists::Act;
        if let Some(a) = self.ask_all {
            return a;
        }
        let act = crate::exists::decide(rules, info.src_size, info.src_date, info.dst_size, info.dst_date);
        if act != Act::Ask {
            return act;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.emit.send(Event::ExistsAsk { id, info: Box::new(info), reply: tx });
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok((a, all)) => {
                    if all {
                        self.ask_all = Some(a);
                    }
                    return a;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !self.abort.is_set() => continue,
                Err(_) => return Act::Skip,
            }
        }
    }
}

/// Breitensuche ab `roots` bis zur Tiefe `depth` (0 = unbegrenzt, 1 = nur die Startordner).
/// `found` bekommt jeden gelesenen Ordner mit seinen Einträgen.
pub fn scan_tree<E>(
    roots: &[String],
    depth: u32,
    follow_links: bool,
    aborted: &dyn Fn() -> bool,
    list: &mut dyn FnMut(&str) -> Result<Vec<FileEntry>, E>,
    found: &mut dyn FnMut(&str, &[FileEntry]),
) -> Result<(), E> {
    let mut todo: std::collections::VecDeque<(String, u32)> = roots.iter().map(|r| (r.clone(), 1)).collect();
    while let Some((path, level)) = todo.pop_front() {
        if aborted() {
            return Ok(());
        }
        let entries = list(&path)?;
        found(&path, &entries);
        if depth == 0 || level < depth {
            for e in entries.iter().filter(|e| e.is_dir && !skip_link(e, follow_links) && e.name != "." && e.name != "..") {
                todo.push_back((join(&path, &e.name), level + 1));
            }
        }
    }
    Ok(())
}

pub fn skip_link(e: &FileEntry, follow_links: bool) -> bool {
    e.is_dir && e.is_link && !follow_links
}

fn is_ascii_name(name: &str, prefs: &TransferPrefs) -> bool {
    match prefs.mode {
        1 => false,
        2 => true,
        _ => {
            let lower = name.to_ascii_lowercase();
            prefs.ascii_exts.iter().any(|e| !e.is_empty() && lower.ends_with(e.as_str()))
        }
    }
}

impl Worker {
    fn new(emit: Emit, abort: Abort) -> Worker {
        let e2 = emit.clone();
        let log: Logger = Arc::new(move |k, s| e2.send(Event::Log(k, s)));
        Worker { cache: DirCache::new(false, None), emit, abort, proto: None, keepalive: 30, ka_cmd: "NOOP".into(), ka_stop: 0, last_activity: Instant::now(), last_user: Instant::now(), log, ask_all: None }
    }

    fn run(mut self, rx: Receiver<Cmd>) {
        loop {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(cmd) => {
                    self.emit.send(Event::Busy(true));
                    self.handle(cmd);
                    self.last_activity = Instant::now();
                    self.last_user = Instant::now();
                    self.emit.send(Event::Busy(false));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.proto.is_some()
                        && self.keepalive > 0
                        && self.last_activity.elapsed() > Duration::from_secs(self.keepalive)
                        && (self.ka_stop == 0 || self.last_user.elapsed() < Duration::from_secs(self.ka_stop * 60))
                    {
                        self.last_activity = Instant::now();
                        let cmd = self.ka_cmd.clone();
                        let r = match self.proto.as_mut().unwrap() {
                            Proto::Ftp(f) if cmd != "NOOP" => f.raw(&cmd).map(|_| ()),
                            p => p.noop(),
                        };
                        if let Err(e) = r {
                            self.lost(e);
                        }
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    if let Some(p) = self.proto.take() {
                        p.quit();
                    }
                    return;
                }
            }
        }
    }

    fn lost(&mut self, e: RemoteError) {
        (self.log)(LogKind::Error, e.to_string());
        self.proto = None;
        self.emit.send(Event::Disconnected);
    }

    fn send_listing(&mut self) {
        let Some(p) = self.proto.as_mut() else { return };
        match p.list() {
            Ok(entries) => {
                let cwd = p.cwd();
                let raw = p.raw_listing();
                self.cache.put(&cwd, entries.clone(), raw.clone(), Instant::now());
                self.emit.send(Event::Listing { cwd, entries, raw });
            }
            Err(e) => self.fail(e),
        }
    }

    /// Nach einem Ordnerwechsel: gemerkte Liste, wenn sie noch gilt, sonst frisch listen.
    fn send_listing_cached(&mut self) {
        let Some(p) = self.proto.as_ref() else { return };
        let cwd = p.cwd();
        match self.cache.get(&cwd, Instant::now()) {
            Some((entries, raw)) => {
                (self.log)(LogKind::Info, format!("{}: {cwd}", tr("Listing from cache")));
                self.emit.send(Event::Listing { cwd, entries, raw });
            }
            None => self.send_listing(),
        }
    }

    fn fail(&mut self, e: RemoteError) {
        match e {
            RemoteError::Io(_) | RemoteError::Closed => self.lost(e),
            other => {
                (self.log)(LogKind::Error, other.to_string());
                self.emit.send(Event::Error(other.to_string()));
            }
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Connect(spec) => self.connect(spec),
            Cmd::Disconnect => {
                if let Some(p) = self.proto.take() {
                    p.quit();
                }
                (self.log)(LogKind::Info, tr("Connection closed"));
                self.emit.send(Event::Disconnected);
            }
            _ if self.proto.is_none() => {
                (self.log)(LogKind::Error, tr("Not connected"));
            }
            Cmd::Refresh => self.send_listing(),
            Cmd::Cd(path) => {
                let r = self.proto.as_mut().unwrap().cd(&path);
                match r {
                    Ok(_) => self.send_listing_cached(),
                    Err(e) => self.fail(e),
                }
            }
            Cmd::CdUp => {
                let r = self.proto.as_mut().unwrap().cdup();
                match r {
                    Ok(_) => self.send_listing_cached(),
                    Err(e) => self.fail(e),
                }
            }
            Cmd::Mkdir(name) => {
                let cwd = self.proto.as_ref().unwrap().cwd();
                let r = self.proto.as_mut().unwrap().mkdir(&join(&cwd, &name));
                if let Err(e) = r {
                    self.fail(e);
                }
                self.send_listing();
            }
            Cmd::Delete(entries) => {
                let cwd = self.proto.as_ref().unwrap().cwd();
                for e in entries {
                    if self.abort.is_set() {
                        break;
                    }
                    let path = join(&cwd, &e.name);
                    let r = if e.is_dir && !e.is_link { self.delete_tree(&path) } else { self.proto.as_mut().unwrap().delete(&path) };
                    if let Err(err) = r {
                        self.fail(err);
                        if self.proto.is_none() {
                            return;
                        }
                    }
                }
                self.abort.clear();
                self.send_listing();
            }
            Cmd::NewFile(name) => {
                let cwd = self.proto.as_ref().unwrap().cwd();
                let target = join(&cwd, &name);
                if self.proto.as_mut().unwrap().size(&target).is_some() {
                    (self.log)(LogKind::Error, format!("{target}: {}", tr("File already exists")));
                } else {
                    let dir = std::env::temp_dir().join(format!("transfer-new-{}", std::process::id()));
                    let empty = dir.join("empty");
                    let made = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&empty, b""));
                    let r = match made {
                        Err(e) => Err(RemoteError::from(e)),
                        Ok(()) => {
                            let abort = self.abort.clone();
                            match self.proto.as_mut().unwrap() {
                                Proto::Ftp(f) => f.upload(&empty, &target, false, 0, 0, &abort, &mut |_| {}),
                                Proto::Sftp(s) => s.upload(&empty, &target, 0, 0, &abort, &mut |_| {}),
                                Proto::Dav(d) => d.upload(&empty, &target, 0, &abort, &mut |_| {}),
                            }
                        }
                    };
                    let _ = std::fs::remove_file(&empty);
                    if let Err(e) = r {
                        self.fail(e);
                    }
                }
                self.send_listing();
            }
            Cmd::Move(names, target) => {
                let cwd = self.proto.as_ref().unwrap().cwd();
                for n in names {
                    let to = remote_move_target(&cwd, &target, &n);
                    if let Err(e) = self.proto.as_mut().unwrap().rename(&join(&cwd, &n), &to) {
                        self.fail(e);
                        break;
                    }
                }
                self.send_listing();
            }
            Cmd::Rename(a, b) => {
                let cwd = self.proto.as_ref().unwrap().cwd();
                let r = self.proto.as_mut().unwrap().rename(&join(&cwd, &a), &join(&cwd, &b));
                if let Err(e) = r {
                    self.fail(e);
                }
                self.send_listing();
            }
            Cmd::Chmod(names, mode) => {
                let cwd = self.proto.as_ref().unwrap().cwd();
                for n in names {
                    let r = self.proto.as_mut().unwrap().chmod(&join(&cwd, &n), mode);
                    if let Err(e) = r {
                        self.fail(e);
                        if self.proto.is_none() {
                            return;
                        }
                    }
                }
                self.send_listing();
            }
            Cmd::ChmodTree { items, mode, dir_mode, recurse, files, dirs, set_mode, uid, gid } => {
                let cwd = self.proto.as_ref().unwrap().cwd();
                let mut targets: Vec<(String, u32)> = Vec::new();
                for (n, is_dir, is_link) in items {
                    let p = join(&cwd, &n);
                    if (is_dir && dirs) || (!is_dir && files) {
                        targets.push((p.clone(), if is_dir { dir_mode } else { mode }));
                    }
                    // In einen markierten Link hinein geht es nicht, geändert wird nur er selbst
                    if is_dir && !is_link && recurse {
                        let mut fl = Vec::new();
                        let mut dl = Vec::new();
                        if let Err(e) = self.walk_own(&p, "", &mut fl, &mut dl) {
                            self.fail(e);
                            if self.proto.is_none() {
                                return;
                            }
                            continue;
                        }
                        if dirs {
                            targets.extend(dl.iter().map(|d| (join(&p, d), dir_mode)));
                        }
                        if files {
                            targets.extend(fl.iter().map(|f| (join(&p, f), mode)));
                        }
                    }
                }
                for (t, m) in targets {
                    if self.abort.is_set() {
                        break;
                    }
                    let proto = self.proto.as_mut().unwrap();
                    let r = proto.chown(&t, uid, gid).and_then(|_| if set_mode { proto.chmod(&t, m) } else { Ok(()) });
                    if let Err(e) = r {
                        self.fail(match e {
                            RemoteError::Server(s) => RemoteError::Server(format!("{t}: {s}")),
                            e => e,
                        });
                        if self.proto.is_none() {
                            return;
                        }
                    }
                }
                self.abort.clear();
                self.send_listing();
            }
            Cmd::Fetch { cwd, items, dest, limit, done } => {
                let r = self.fetch(&cwd, &items, &dest, limit);
                if let Err(e) = &r {
                    (self.log)(LogKind::Error, e.clone());
                }
                let _ = done.send(r);
            }
            Cmd::Accounts { done } => {
                if let Some(Proto::Sftp(s)) = &mut self.proto {
                    let _ = done.send(s.accounts());
                }
            }
            Cmd::Raw(c) => {
                let r = match self.proto.as_mut().unwrap() {
                    Proto::Ftp(f) => f.raw(&c).map(|_| ()),
                    Proto::Sftp(_) => {
                        (self.log)(LogKind::Error, tr("Current SFTP session does not support the command you requested. A Separate shell session may be opened to process the command."));
                        Ok(())
                    }
                    Proto::Dav(_) => {
                        (self.log)(LogKind::Error, dav_unsupported().to_string());
                        Ok(())
                    }
                };
                if let Err(e) = r {
                    self.fail(e);
                }
            }
            Cmd::Job(job, prefs) => {
                self.ask_all = None;
                self.run_job(job, prefs)
            }
            Cmd::MkdirPath(p) => {
                if let Err(e) = self.proto.as_mut().unwrap().mkdir(&p) {
                    (self.log)(LogKind::Info, e.to_string());
                }
            }
            Cmd::Op { id, path, op } => {
                self.emit.send(Event::JobStart { id });
                let proto = self.proto.as_mut().unwrap();
                let r = match &op {
                    QueueOp::Delete { is_dir: true } => self.delete_tree(&path),
                    QueueOp::Delete { is_dir: false } => proto.delete(&path),
                    QueueOp::Rename(to) => proto.rename(&path, to),
                    QueueOp::Move(dir) => {
                        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                        proto.rename(&path, &join(dir, &name))
                    }
                    QueueOp::Chmod(m) => proto.chmod(&path, *m),
                    QueueOp::Raw(c) => match proto {
                        Proto::Ftp(f) => f.raw(c).map(|_| ()),
                        Proto::Sftp(_) => Err(RemoteError::Other(tr("Current SFTP session does not support the command you requested. A Separate shell session may be opened to process the command."))),
                        Proto::Dav(_) => Err(dav_unsupported()),
                    },
                };
                let ok = r.is_ok();
                let msg = r.as_ref().err().map(|e| e.to_string()).unwrap_or_default();
                if let Err(e) = r {
                    if !matches!(e, RemoteError::Other(_)) {
                        self.fail(e);
                    }
                }
                self.emit.send(Event::JobDone { id, ok, msg });
                if self.proto.is_some() {
                    self.send_listing();
                }
            }
            Cmd::Scan { id, roots, depth, follow_links } => {
                let abort = self.abort.clone();
                let emit = self.emit.clone();
                let proto = self.proto.as_mut().unwrap();
                let r = scan_tree(&roots, depth, follow_links, &|| abort.is_set(), &mut |p| proto.list_path(p), &mut |p, es| {
                    emit.send(Event::ScanDir { id, path: p.to_string(), entries: es.to_vec() })
                });
                let aborted = self.abort.is_set();
                self.abort.clear();
                match r {
                    Ok(()) => self.emit.send(Event::ScanDone { id, ok: !aborted, msg: if aborted { tr("Aborted") } else { String::new() } }),
                    Err(e) => {
                        self.emit.send(Event::ScanDone { id, ok: false, msg: e.to_string() });
                        self.fail(e);
                    }
                }
            }
            Cmd::Tree { id, path, follow_links } => {
                let mut files = Vec::new();
                let mut dirs = Vec::new();
                match self.walk(&path, "", follow_links, &mut files, &mut dirs) {
                    Ok(()) => self.emit.send(Event::Tree { id, files, dirs }),
                    Err(e) => {
                        let msg = e.to_string();
                        self.fail(e);
                        self.emit.send(Event::JobDone { id, ok: false, msg });
                    }
                }
            }
            Cmd::FxpDest { path, pasv, secure, to_src, from_src } => {
                let r = self.fxp_dest(&path, pasv, secure, &to_src, &from_src);
                if let Err(e) = &r {
                    (self.log)(LogKind::Error, e.to_string());
                }
                let _ = to_src.send(FxpMsg::Done(r.map_err(|e| e.to_string())));
            }
            Cmd::FxpSource { id, path, name, pasv, secure, to_dest, from_dest } => {
                self.emit.send(Event::JobStart { id });
                self.emit.send(Event::Progress { id, file: name.clone(), done: 0, total: 0 });
                let start = Instant::now();
                let r = self.fxp_source(&path, pasv, secure, &to_dest, &from_dest);
                // The destination reports its own result once its STOR finished.
                let dest = loop {
                    match from_dest.recv_timeout(Duration::from_secs(24 * 3600)) {
                        Ok(FxpMsg::Done(d)) => break d,
                        Ok(_) => continue,
                        Err(_) => break Err("FXP destination did not answer".to_string()),
                    }
                };
                match (r, dest) {
                    (Ok(()), Ok(())) => {
                        self.log_done(&name, 0, start);
                        self.emit.send(Event::JobDone { id, ok: true, msg: String::new() });
                    }
                    (Err(e), _) => {
                        (self.log)(LogKind::Error, e.to_string());
                        self.emit.send(Event::JobDone { id, ok: false, msg: e.to_string() });
                    }
                    (_, Err(e)) => self.emit.send(Event::JobDone { id, ok: false, msg: e }),
                }
            }
        }
    }

    /// Einträge des Ordners `cwd` nach `dest` holen, für das Ziehen in den Explorer. Erst die
    /// Größe zusammenzählen (Ordner aufgelistet), über `limit` wird nichts geladen.
    fn fetch(&mut self, cwd: &str, items: &[(String, bool)], dest: &Path, limit: u64) -> Result<Vec<PathBuf>, String> {
        // (Remote-Pfad, lokaler Pfad, Größe) aller Dateien, dazu die anzulegenden Ordner
        let mut files: Vec<(String, PathBuf, u64)> = Vec::new();
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut top = Vec::new();
        for (name, is_dir) in items {
            let remote = join(cwd, name);
            let local = dest.join(local_name(name));
            top.push(local.clone());
            if *is_dir {
                let (mut fl, mut dl) = (Vec::new(), Vec::new());
                self.walk(&remote, "", false, &mut fl, &mut dl).map_err(|e| e.to_string())?;
                let under = |rel: &str| rel.split('/').fold(local.clone(), |p, part| p.join(local_name(part)));
                dirs.push(local.clone());
                dirs.extend(dl.iter().map(|d| under(d)));
                files.extend(fl.iter().map(|(f, size)| (join(&remote, f), under(f), *size)));
            } else {
                let size = self.proto.as_mut().unwrap().size(&remote).unwrap_or(0);
                files.push((remote, local, size));
            }
        }
        let total: u64 = files.iter().map(|f| f.2).sum();
        if total > limit {
            return Err(format!("{} ({} / {})", tr("Too large to drag out, please use the queue"), crate::files::size_total(total), crate::files::size_total(limit)));
        }
        for d in &dirs {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        let abort = self.abort.clone();
        for (remote, local, _) in &files {
            let mut progress = |_: u64| {};
            let r = match self.proto.as_mut().unwrap() {
                Proto::Ftp(f) => f.download(remote, local, false, 0, 0, &abort, &mut progress),
                Proto::Sftp(s) => s.download(remote, local, 0, 0, &abort, &mut progress),
                Proto::Dav(d) => d.download(remote, local, 0, 0, &abort, &mut progress),
            };
            r.map_err(|e| format!("{remote}: {e}"))?;
        }
        Ok(top)
    }

    fn walk(&mut self, root: &str, rel: &str, follow_links: bool, files: &mut Vec<(String, u64)>, dirs: &mut Vec<String>) -> Result<(), RemoteError> {
        let path = if rel.is_empty() { root.to_string() } else { join(root, rel) };
        let entries = self.proto.as_mut().unwrap().list_path(&path)?;
        for e in entries {
            if skip_link(&e, follow_links) {
                continue;
            }
            let r = if rel.is_empty() { e.name.clone() } else { format!("{rel}/{}", e.name) };
            if e.is_dir {
                dirs.push(r.clone());
                self.walk(root, &r, follow_links, files, dirs)?;
            } else {
                files.push((r, e.size));
            }
        }
        Ok(())
    }

    /// Wie `walk`, aber ohne jeden Link: Rechte und Besitzer träfen sein Ziel, das irgendwo auf dem
    /// Server liegen kann.
    fn walk_own(&mut self, root: &str, rel: &str, files: &mut Vec<String>, dirs: &mut Vec<String>) -> Result<(), RemoteError> {
        let path = if rel.is_empty() { root.to_string() } else { join(root, rel) };
        for e in self.proto.as_mut().unwrap().list_path(&path)? {
            if e.is_link {
                continue;
            }
            let r = if rel.is_empty() { e.name.clone() } else { format!("{rel}/{}", e.name) };
            if e.is_dir {
                dirs.push(r.clone());
                self.walk_own(root, &r, files, dirs)?;
            } else {
                files.push(r);
            }
        }
        Ok(())
    }

    fn fxp_ftp(&mut self) -> Result<&mut Ftp, RemoteError> {
        match self.proto.as_mut() {
            Some(Proto::Ftp(f)) => Ok(f),
            _ => Err(RemoteError::Other(tr("FXP is only possible between two FTP servers"))),
        }
    }

    fn fxp_dest(&mut self, path: &str, pasv: bool, secure: bool, to_src: &Sender<FxpMsg>, from_src: &Receiver<FxpMsg>) -> Result<(), RemoteError> {
        let f = self.fxp_ftp()?;
        // Die PORT-Seite verbindet sich und ist bei sicherem FXP der TLS-Client (SSCN ON)
        f.fxp_prepare(secure, !pasv)?;
        fxp_handshake(f, pasv, to_src, from_src)?;
        let r = f.cmd(&format!("STOR {path}"))?;
        if r.code != 150 && r.code != 125 {
            return Err(RemoteError::Server(r.text));
        }
        let _ = to_src.send(FxpMsg::StorStarted);
        f.set_timeout(Duration::from_secs(24 * 3600));
        let r = f.read_final();
        f.restore_timeout();
        r
    }

    fn fxp_source(&mut self, path: &str, pasv: bool, secure: bool, to_dest: &Sender<FxpMsg>, from_dest: &Receiver<FxpMsg>) -> Result<(), RemoteError> {
        let f = match self.fxp_ftp() {
            Ok(f) => f,
            Err(e) => {
                let _ = to_dest.send(FxpMsg::Done(Err(e.to_string())));
                return Err(e);
            }
        };
        if let Err(e) = f.fxp_prepare(secure, !pasv) {
            let _ = to_dest.send(FxpMsg::Done(Err(e.to_string())));
            return Err(e);
        }
        fxp_handshake(f, pasv, to_dest, from_dest)?;
        match from_dest.recv_timeout(Duration::from_secs(120)) {
            Ok(FxpMsg::StorStarted) => {}
            Ok(FxpMsg::Done(Err(e))) => return Err(RemoteError::Other(e)),
            _ => return Err(RemoteError::Other("FXP: destination did not start STOR".into())),
        }
        let r = f.cmd(&format!("RETR {path}"))?;
        if r.code != 150 && r.code != 125 {
            return Err(RemoteError::Server(r.text));
        }
        f.set_timeout(Duration::from_secs(24 * 3600));
        let r = f.read_final();
        f.restore_timeout();
        r
    }

    fn delete_tree(&mut self, path: &str) -> Result<(), RemoteError> {
        let entries = self.proto.as_mut().unwrap().list_path(path)?;
        for e in entries {
            if self.abort.is_set() {
                return Err(RemoteError::Aborted);
            }
            let p = join(path, &e.name);
            if e.is_dir && !e.is_link {
                self.delete_tree(&p)?;
            } else {
                self.proto.as_mut().unwrap().delete(&p)?;
            }
        }
        self.proto.as_mut().unwrap().rmdir(path)
    }

    fn connect(&mut self, spec: ConnectSpec) {
        if let Some(p) = self.proto.take() {
            p.quit();
        }
        self.abort.clear();
        self.keepalive = spec.keepalive;
        self.ka_cmd = spec.ka_cmd.clone();
        self.cache = DirCache::new(spec.cache_on, spec.cache_expire);
        self.cache.refresh_on_xfer = spec.cache_refresh;
        self.ka_stop = spec.ka_stop;
        let site = &spec.site;
        let user = if site.login_type == 0 || site.anonymous || site.user.is_empty() {
            "anonymous".to_string()
        } else {
            site.user.clone()
        };
        let pass = if user == "anonymous" && site.pass.is_empty() { spec.email.clone() } else { site.pass.clone() };
        let timeout = Duration::from_secs(spec.timeout.max(5));
        let mut attempt = 0;
        loop {
            let rejected: Arc<Mutex<Option<TrustRequest>>> = Arc::new(Mutex::new(None));
            let result = match site.conn_type() {
                t if t.is_dav() => crate::dav::Dav::connect(
                    &crate::dav::DavOptions {
                        host: site.host.clone(),
                        port: site.port,
                        https: t == ConnType::WebDavs,
                        root: site.dav_root.clone(),
                        user: if site.login_type == 0 { String::new() } else { site.user.clone() },
                        pass: if site.login_type == 0 { String::new() } else { site.pass.clone() },
                        timeout,
                        trusted: spec.trusted.clone(),
                        proxy: spec.tweaks.proxy.clone(),
                        bind: spec.tweaks.bind_ip,
                        translate_f: site.dav_translate_f,
                        full_destination: site.dav_full_destination,
                        mkcol_no_slash: site.dav_mkcol_no_slash,
                        no_props: site.dav_no_props,
                    },
                    self.log.clone(),
                    rejected.clone(),
                )
                .map(Proto::Dav),
                ConnType::Sftp => Sftp::connect(
                    &SftpOptions {
                        host: site.host.clone(),
                        port: site.port,
                        user: user.clone(),
                        pass: pass.clone(),
                        key_file: site.key_file.clone(),
                        key_pass: site.key_pass.clone(),
                        timeout,
                        trust: spec.ssh_trust.clone(),
                        bind: spec.tweaks.bind_ip,
                        sock: spec.tweaks.sock,
                        algos: spec.sftp_algos.clone(),
                        compress_not_lan: spec.sftp_compress_not_lan,
                        default_keys: spec.sftp_default_keys.clone(),
                        proxy: spec.tweaks.proxy.clone(),
                    },
                    self.log.clone(),
                    rejected.clone(),
                )
                .map(Proto::Sftp),
                t => Ftp::connect(
                    &FtpOptions {
                        tw: spec.tweaks.clone(),
                        host: site.host.clone(),
                        port: site.port,
                        user: user.clone(),
                        pass: pass.clone(),
                        tls: match t {
                            ConnType::FtpImplicit => TlsMode::Implicit,
                            ConnType::FtpAuthSsl => TlsMode::AuthSsl,
                            ConnType::FtpAuthTls => TlsMode::AuthTls,
                            _ => TlsMode::None,
                        },
                        passive: site.passive().unwrap_or(spec.passive_default),
                        timeout,
                        trusted: spec.trusted.clone(),
                    },
                    self.log.clone(),
                    rejected.clone(),
                )
                .map(Proto::Ftp),
            };
            match result {
                Ok(mut p) => {
                    if !site.remote_path.is_empty() {
                        if let Err(e) = p.cd(&site.remote_path) {
                            (self.log)(LogKind::Error, e.to_string());
                        }
                    }
                    let cwd = p.cwd();
                    self.proto = Some(p);
                    self.emit.send(Event::Connected { cwd });
                    self.send_listing();
                    return;
                }
                Err(e) => {
                    if let Some(req) = rejected.lock().unwrap().take() {
                        (self.log)(LogKind::Error, format!("{}: {}", tr("Certificate"), req.reason));
                        self.emit.send(Event::Trust(req));
                        self.emit.send(Event::ConnectFailed(e.to_string()));
                        return;
                    }
                    let retryable = !matches!(e, RemoteError::Login(_) | RemoteError::Untrusted(_));
                    attempt += 1;
                    if !retryable || attempt > spec.retries || self.abort.is_set() {
                        // Die App schreibt die Meldung bei ConnectFailed selbst ins Log.
                        self.abort.clear();
                        self.emit.send(Event::ConnectFailed(e.to_string()));
                        return;
                    }
                    (self.log)(LogKind::Error, e.to_string());
                    (self.log)(
                        LogKind::Info,
                        trf("Delaying for %d seconds before reconnect attempt #%d", &[&spec.retry_delay.to_string(), &attempt.to_string()]),
                    );
                    let until = Instant::now() + Duration::from_secs(spec.retry_delay);
                    while Instant::now() < until {
                        if self.abort.is_set() {
                            self.abort.clear();
                            self.emit.send(Event::ConnectFailed(tr("Cancelled")));
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }

    fn run_job(&mut self, job: Job, prefs: TransferPrefs) {
        self.abort.clear();
        self.emit.send(Event::JobStart { id: job.id });
        let r = match job.dir {
            Direction::Download => {
                if job.is_dir {
                    self.download_tree(&job, &job.remote, &job.local, &prefs)
                } else {
                    self.download_file(&job, &job.remote, &job.local, job.size, &prefs)
                }
            }
            Direction::Upload => {
                if job.is_dir {
                    self.upload_tree(&job, &job.local, &job.remote, &prefs)
                } else {
                    let size = std::fs::metadata(&job.local).map(|m| m.len()).unwrap_or(job.size);
                    self.upload_file(&job, &job.local, &job.remote, size, &prefs)
                }
            }
        };
        self.abort.clear();
        match r {
            Ok(()) => self.emit.send(Event::JobDone { id: job.id, ok: true, msg: String::new() }),
            Err(e) => {
                let msg = e.to_string();
                (self.log)(LogKind::Error, msg.clone());
                // Erst der Abriss, dann das Ende des Auftrags: so lässt sich erkennen, dass er an der
                // Verbindung lag und es sich lohnt, ihn zu wiederholen
                if matches!(e, RemoteError::Io(_) | RemoteError::Closed) && self.proto.is_some() {
                    // The control connection may be gone; a NOOP tells.
                    if self.proto.as_mut().unwrap().noop().is_err() {
                        self.proto = None;
                        self.emit.send(Event::Disconnected);
                    }
                }
                self.emit.send(Event::JobDone { id: job.id, ok: false, msg });
            }
        }
    }

    fn download_file(&mut self, job: &Job, remote: &str, local: &Path, size: u64, prefs: &TransferPrefs) -> Result<(), RemoteError> {
        let name = remote.rsplit('/').next().unwrap_or(remote).to_string();
        let ascii = is_ascii_name(&name, prefs);
        let total = if size > 0 { size } else { self.proto.as_mut().unwrap().size(remote).unwrap_or(0) };
        let meta = std::fs::metadata(local).ok();
        let mut local = local.to_path_buf();
        let resume = match meta {
            None => 0,
            Some(m) => {
                let dst_date = m.modified().ok().map(|t| chrono::DateTime::<chrono::Utc>::from(t).naive_utc());
                let src_date = self.proto.as_mut().unwrap().mdtm(remote);
                let info = ExistsInfo { name: name.clone(), src: remote.to_string(), dst: local.display().to_string(), src_size: total, dst_size: m.len(), src_date, dst_date };
                match self.exists_action(job.id, &prefs.exists, info) {
                    crate::exists::Act::Skip => {
                        (self.log)(LogKind::Info, trf("Skipped: %s", &[&name]));
                        self.emit.send(Event::Skipped { id: job.id, src: remote.to_string(), dst: local.display().to_string() });
                        return Ok(());
                    }
                    crate::exists::Act::Resume if !ascii && m.len() < total && m.len() > 0 => m.len(),
                    crate::exists::Act::Rename => {
                        let dir = local.parent().map(Path::to_path_buf).unwrap_or_default();
                        let fname = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        local = dir.join(crate::exists::unique_name(&fname, &|n| dir.join(n).exists()));
                        0
                    }
                    _ => 0,
                }
            }
        };
        let local = local.as_path();
        if let Some(p) = local.parent() {
            std::fs::create_dir_all(p)?;
            if prefs.check_space {
                if let Some(free) = crate::files::free_space(p) {
                    if free < total.saturating_sub(resume) {
                        return Err(RemoteError::Other(format!("{}: {}", tr("Not enough free disk space"), crate::files::size_total(total))));
                    }
                }
            }
        }
        (self.log)(LogKind::Info, trf("Downloading %s", &[remote]));
        let start = Instant::now();
        let emit = self.emit.clone();
        let id = job.id;
        let mut last = Instant::now() - Duration::from_secs(1);
        let file = name.clone();
        let mut progress = |done: u64| {
            if last.elapsed() > Duration::from_millis(100) {
                last = Instant::now();
                emit.send(Event::Progress { id, file: file.clone(), done, total });
            }
        };
        let abort = self.abort.clone();
        let r = match self.proto.as_mut().unwrap() {
            Proto::Ftp(f) => f.download(remote, local, ascii, resume, prefs.limit_down, &abort, &mut progress),
            Proto::Sftp(s) => s.download(remote, local, resume, prefs.limit_down, &abort, &mut progress),
            Proto::Dav(d) => d.download(remote, local, resume, prefs.limit_down, &abort, &mut progress),
        };
        r?;
        self.log_done(&name, total.saturating_sub(resume), start);
        Ok(())
    }

    fn upload_file(&mut self, job: &Job, local: &Path, remote: &str, size: u64, prefs: &TransferPrefs) -> Result<(), RemoteError> {
        if self.cache.refresh_on_xfer {
            self.cache.invalidate(&parent(remote));
        }
        let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let ascii = is_ascii_name(&name, prefs) && !(prefs.mode == 0 && prefs.smart && file_looks_binary(local));
        let existing = self.proto.as_mut().unwrap().size(remote);
        let mut remote = remote.to_string();
        let resume = match existing {
            None => 0,
            Some(r) => {
                let src_date = std::fs::metadata(local).and_then(|m| m.modified()).ok().map(|t| chrono::DateTime::<chrono::Utc>::from(t).naive_utc());
                let dst_date = self.proto.as_mut().unwrap().mdtm(&remote);
                let info = ExistsInfo { name: name.clone(), src: local.display().to_string(), dst: remote.clone(), src_size: size, dst_size: r, src_date, dst_date };
                match self.exists_action(job.id, &prefs.exists, info) {
                    crate::exists::Act::Skip => {
                        (self.log)(LogKind::Info, trf("Skipped: %s", &[&name]));
                        self.emit.send(Event::Skipped { id: job.id, src: local.display().to_string(), dst: remote.clone() });
                        return Ok(());
                    }
                    crate::exists::Act::Resume if !ascii && r < size && r > 0 => r,
                    crate::exists::Act::Rename => {
                        let dir = parent(&remote);
                        let fname = remote.rsplit('/').next().unwrap_or(&remote).to_string();
                        let proto = self.proto.as_mut().unwrap();
                        let mut taken = |n: &str| proto.size(&join(&dir, n)).is_some();
                        let mut free = fname.clone();
                        for k in 1.. {
                            let (stem, ext) = match fname.rsplit_once('.') {
                                Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
                                _ => (fname.clone(), String::new()),
                            };
                            free = format!("{stem} ({k}){ext}");
                            if !taken(&free) || k > 999 {
                                break;
                            }
                        }
                        remote = join(&dir, &free);
                        0
                    }
                    _ => 0,
                }
            }
        };
        let remote = remote.as_str();
        (self.log)(LogKind::Info, trf("Uploading %s", &[&local.display().to_string()]));
        let start = Instant::now();
        let emit = self.emit.clone();
        let id = job.id;
        let mut last = Instant::now() - Duration::from_secs(1);
        let file = name.clone();
        let mut progress = |done: u64| {
            if last.elapsed() > Duration::from_millis(100) {
                last = Instant::now();
                emit.send(Event::Progress { id, file: file.clone(), done, total: size });
            }
        };
        let abort = self.abort.clone();
        let r = match self.proto.as_mut().unwrap() {
            Proto::Ftp(f) => f.upload(local, remote, ascii, resume, prefs.limit_up, &abort, &mut progress),
            Proto::Sftp(s) => s.upload(local, remote, resume, prefs.limit_up, &abort, &mut progress),
            Proto::Dav(d) => {
                if resume > 0 {
                    // WebDAV kennt kein Fortsetzen beim Hochladen
                    (self.log)(LogKind::Info, tr("WebDAV cannot resume uploads, the file is sent again"));
                }
                d.upload(local, remote, prefs.limit_up, &abort, &mut progress)
            }
        };
        r?;
        self.log_done(&name, size.saturating_sub(resume), start);
        Ok(())
    }

    fn log_done(&self, name: &str, bytes: u64, start: Instant) {
        let secs = start.elapsed().as_secs_f64().max(0.001);
        (self.log)(
            LogKind::Success,
            trf(
                "Transferred: %s %s in %s (%s)",
                &[name, &crate::files::size_total(bytes), &format!("{:.2} s", secs), &crate::files::speed(bytes as f64 / secs)],
            ),
        );
    }

    fn download_tree(&mut self, job: &Job, remote: &str, local: &Path, prefs: &TransferPrefs) -> Result<(), RemoteError> {
        std::fs::create_dir_all(local)?;
        let entries = self.proto.as_mut().unwrap().list_path(remote)?;
        for e in entries {
            if self.abort.is_set() {
                return Err(RemoteError::Aborted);
            }
            if crate::skip::skipped(&prefs.skip, &e.name, e.is_dir) {
                (self.log)(LogKind::Info, trf("Skipped: %s", &[&e.name]));
                continue;
            }
            if skip_link(&e, prefs.follow_links) {
                (self.log)(LogKind::Info, trf("Skipped: %s", &[&e.name]));
                continue;
            }
            let r = join(remote, &e.name);
            let l = local.join(convert_case(&local_name(&e.name), prefs.case));
            if e.is_dir {
                self.download_tree(job, &r, &l, prefs)?;
            } else {
                self.download_file(job, &r, &l, e.size, prefs)?;
            }
        }
        Ok(())
    }

    fn upload_tree(&mut self, job: &Job, local: &Path, remote: &str, prefs: &TransferPrefs) -> Result<(), RemoteError> {
        let created = self.proto.as_mut().unwrap().mkdir(remote).is_ok();
        let r = self.upload_tree_inner(job, local, remote, prefs);
        // Einstellungen > Übertragung > "Leere Ordner nach Upload-Fehler entfernen": RMD
        // scheitert bei vollen Ordnern von selbst, die tiefsten kommen zuerst dran
        if r.is_err() && created && prefs.rm_empty && !self.abort.is_set() && self.proto.as_mut().unwrap().rmdir(remote).is_ok() {
            (self.log)(LogKind::Info, format!("{}: {remote}", tr("Removed empty folder")));
        }
        r
    }

    fn upload_tree_inner(&mut self, job: &Job, local: &Path, remote: &str, prefs: &TransferPrefs) -> Result<(), RemoteError> {
        let entries = list_local(local, true)?;
        for e in entries {
            if self.abort.is_set() {
                return Err(RemoteError::Aborted);
            }
            if crate::skip::skipped(&prefs.skip, &e.name, e.is_dir) {
                (self.log)(LogKind::Info, trf("Skipped: %s", &[&e.name]));
                continue;
            }
            if skip_link(&e, prefs.follow_links) {
                (self.log)(LogKind::Info, trf("Skipped: %s", &[&e.name]));
                continue;
            }
            let l = local.join(&e.name);
            let r = join(remote, &convert_case(&e.name, prefs.case));
            if e.is_dir {
                self.upload_tree(job, &l, &r, prefs)?;
            } else {
                self.upload_file(job, &l, &r, e.size, prefs)?;
            }
        }
        Ok(())
    }
}

/// Zielpfad beim Verschieben von `name` aus `cwd` nach `target` (relativ oder ab der Wurzel).
pub fn remote_move_target(cwd: &str, target: &str, name: &str) -> String {
    let t = target.trim_end_matches('/');
    // Von "/" bleibt nichts übrig, und das wäre der offene Ordner
    join(&if t.is_empty() && !target.is_empty() { "/".to_string() } else { join(cwd, t) }, name)
}

pub fn remote_parent(path: &str) -> String {
    parent(path)
}

pub fn remote_join(dir: &str, name: &str) -> String {
    join(dir, name)
}

/// FXP-Übergabe: die PASV-Seite schickt ihre Adresse, die PORT-Seite meldet "PORT angenommen".
/// Fehler gehen auch an die andere Seite, damit sie nicht bis zum Timeout wartet.
fn fxp_handshake(f: &mut Ftp, pasv: bool, tx: &Sender<FxpMsg>, rx: &Receiver<FxpMsg>) -> Result<(), RemoteError> {
    if pasv {
        let r = f.cmd("PASV")?;
        if r.code != 227 {
            let _ = tx.send(FxpMsg::Done(Err(r.text.clone())));
            return Err(RemoteError::Server(r.text));
        }
        let start = r.text.find('(').map(|i| i + 1).unwrap_or(4);
        let end = r.text[start..].find(')').map(|i| i + start).unwrap_or(r.text.len());
        let _ = tx.send(FxpMsg::Addr(r.text[start..end].trim().to_string()));
        match rx.recv_timeout(Duration::from_secs(120)) {
            Ok(FxpMsg::PortOk) => Ok(()),
            Ok(FxpMsg::Done(Err(e))) => Err(RemoteError::Other(e)),
            _ => Err(RemoteError::Other("FXP: other side did not accept PORT".into())),
        }
    } else {
        let addr = match rx.recv_timeout(Duration::from_secs(120)) {
            Ok(FxpMsg::Addr(a)) => a,
            Ok(FxpMsg::Done(Err(e))) => return Err(RemoteError::Other(e)),
            _ => return Err(RemoteError::Other("FXP: other side did not open PASV".into())),
        };
        let r = f.cmd(&format!("PORT {addr}"))?;
        if !(200..300).contains(&r.code) {
            let _ = tx.send(FxpMsg::Done(Err(r.text.clone())));
            return Err(RemoteError::Server(r.text));
        }
        let _ = tx.send(FxpMsg::PortOk);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dav_spec(site: Site) -> ConnectSpec {
        ConnectSpec {
            site,
            timeout: 5,
            retries: 0,
            retry_delay: 0,
            keepalive: 0,
            ka_cmd: "NOOP".into(),
            ka_stop: 0,
            passive_default: true,
            tweaks: crate::ftp::Tweaks::default(),
            cache_on: false,
            cache_expire: None,
            cache_refresh: false,
            sftp_algos: crate::algos::Algos::default(),
            sftp_compress_not_lan: true,
            sftp_default_keys: Vec::new(),
            email: String::new(),
            trusted: Vec::new(),
            ssh_trust: Default::default(),
        }
    }

    fn prefs() -> TransferPrefs {
        TransferPrefs {
            mode: 1,
            ascii_exts: Vec::new(),
            exists: crate::exists::DirRules::always(crate::exists::Act::Overwrite),
            limit_down: 0,
            limit_up: 0,
            case: 0,
            check_space: false,
            skip: Vec::new(),
            smart: false,
            follow_links: false,
            rm_empty: false,
        }
    }

    fn sftp_worker() -> (Worker, std::sync::mpsc::Receiver<Event>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut w = Worker::new(Emit { tx, ctx: egui::Context::default() }, Abort::default());
        w.proto = Some(Proto::Sftp(crate::sftp::testsrv::connect().0));
        (w, rx)
    }

    /// Sitzung, deren Server gerade weggebrochen ist.
    fn cut_worker() -> (Worker, std::sync::mpsc::Receiver<Event>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut w = Worker::new(Emit { tx, ctx: egui::Context::default() }, Abort::default());
        let (s, cut) = crate::sftp::testsrv::connect_cut();
        w.proto = Some(Proto::Sftp(s));
        w.send_listing();
        assert!(rx.try_iter().any(|e| matches!(e, Event::Listing { .. })), "erst steht die Verbindung");
        cut();
        (w, rx)
    }

    #[test]
    fn a_broken_sftp_connection_ends_the_session() {
        let chmod_tree = || Cmd::ChmodTree { items: vec![("a".into(), true, false), ("b".into(), true, false)], mode: 0o644, dir_mode: 0o755, recurse: true, files: true, dirs: true, set_mode: true, uid: None, gid: None };
        // Nach dem Abriss darf auch der zweite Eintrag nicht mehr auf die Verbindung zugreifen
        for cmd in [Cmd::Refresh, Cmd::Cd("/d".into()), Cmd::Mkdir("x".into()), Cmd::Chmod(vec!["a.txt".into(), "b.txt".into()], 0o600), chmod_tree()] {
            let (mut w, rx) = cut_worker();
            w.handle(cmd);
            assert!(w.proto.is_none());
            assert_eq!(rx.try_iter().filter(|e| matches!(e, Event::Disconnected)).count(), 1);
        }
    }

    #[test]
    fn an_error_from_the_server_keeps_the_sftp_session() {
        let (mut w, rx) = sftp_worker();
        w.handle(Cmd::Chmod(vec!["fehlt".into()], 0o600));
        assert!(w.proto.is_some());
        assert!(!rx.try_iter().any(|e| matches!(e, Event::Disconnected)));
    }

    /// Ein Link kann auf eine Datei außerhalb des Ordners zeigen, rekursiv bleibt sie unberührt.
    #[test]
    fn recursive_owner_leaves_links_alone() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut w = Worker::new(Emit { tx, ctx: egui::Context::default() }, Abort::default());
        let (s, files) = crate::sftp::testsrv::connect();
        let mut link = files.lock().unwrap()["/d/b.txt"].clone();
        link.permissions = Some(0o120777);
        files.lock().unwrap().insert("/d/link".into(), link);
        w.proto = Some(Proto::Sftp(s));
        let all = |items: Vec<(String, bool, bool)>, files, dirs| Cmd::ChmodTree { items, mode: 0o640, dir_mode: 0o750, recurse: true, files, dirs, set_mode: false, uid: Some(1000), gid: Some(33) };
        // Der markierte Eintrag ist selbst ein Link: nicht hineingehen
        w.handle(all(vec![("/d".into(), true, true)], true, false));
        assert_eq!(files.lock().unwrap()["/d/b.txt"].uid, Some(0));
        w.handle(all(vec![("/d".into(), true, false)], true, false));
        let id = |n: &str| {
            let f = files.lock().unwrap();
            (f[n].uid, f[n].permissions)
        };
        assert_eq!(id("/d/a.txt"), (Some(1000), Some(0o100644)), "die Rechte bleiben");
        assert_eq!(id("/d/b.txt").0, Some(1000));
        assert_eq!(id("/d/link").0, Some(0));
        assert!(!rx.try_iter().any(|e| matches!(e, Event::Error(_))), "Nur Dateien: der Ordner selbst bleibt außen vor");
        // Meldungen nennen den Eintrag
        w.handle(all(vec![("/d".into(), true, false)], false, true));
        let errors: Vec<String> = rx.try_iter().filter_map(|e| if let Event::Error(t) = e { Some(t) } else { None }).collect();
        assert!(errors.len() == 1 && errors[0].starts_with("/d: "), "{errors:?}");
    }

    /// Die Warteschlange soll einen Auftrag nicht an eine Verbindung geben, die es nicht mehr gibt.
    #[test]
    fn the_break_is_reported_before_the_failed_job() {
        let local = std::env::temp_dir().join(format!("transfer-cut-{}", std::process::id()));
        let job = Job { id: 1, dir: Direction::Download, local: local.clone(), remote: "/d/a.txt".into(), is_dir: false, size: 5 };
        for cmd in [Cmd::Job(job, prefs()), Cmd::Op { id: 1, path: "/d/a.txt".into(), op: QueueOp::Chmod(0o600) }, Cmd::Tree { id: 1, path: "/d".into(), follow_links: false }] {
            let (mut w, rx) = cut_worker();
            w.handle(cmd);
            let order: Vec<&str> = rx
                .try_iter()
                .filter_map(|e| match e {
                    Event::Disconnected => Some("weg"),
                    Event::JobDone { ok: false, .. } => Some("gescheitert"),
                    _ => None,
                })
                .collect();
            assert_eq!(order, ["weg", "gescheitert"]);
        }
        let _ = std::fs::remove_file(&local);
    }

    #[test]
    fn dragged_out_files_are_fetched_into_the_folder() {
        let (mut w, _rx) = sftp_worker();
        let dir = std::env::temp_dir().join(format!("transfer-fetch-{}", std::process::id()));
        let got = w.fetch("/d", &[("a.txt".into(), false)], &dir, 1000).unwrap();
        assert_eq!(got, [dir.join("a.txt")]);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"hallo");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn too_much_is_refused_before_anything_is_fetched() {
        let (mut w, _rx) = sftp_worker();
        let dir = std::env::temp_dir().join(format!("transfer-fetch2-{}", std::process::id()));
        let e = w.fetch("/d", &[("a.txt".into(), false), ("b.txt".into(), false)], &dir, 9).unwrap_err();
        assert!(e.contains("10 Bytes"), "{e}");
        assert!(!dir.exists(), "nichts geladen");
    }

    #[test]
    fn webdav_session_lists_transfers_and_renames() {
        use crate::dav::testsrv::{server, standard};
        let (port, seen) = server(Arc::new(|q, _| standard(q)));
        let (tx, rx) = std::sync::mpsc::channel();
        let mut w = Worker::new(Emit { tx, ctx: egui::Context::default() }, Abort::default());
        let mut site = Site { host: "127.0.0.1".into(), port, user: "pat".into(), pass: "x".into(), dav_root: "/dav/".into(), ..Site::default() };
        site.set_conn_type(crate::sites::ConnType::WebDav);
        w.handle(Cmd::Connect(dav_spec(site)));
        let events: Vec<Event> = rx.try_iter().collect();
        assert!(events.iter().any(|e| matches!(e, Event::Connected { cwd } if cwd == "/")), "verbunden");
        let names: Vec<String> = events
            .iter()
            .find_map(|e| match e {
                Event::Listing { entries, .. } => Some(entries.iter().map(|x| x.name.clone()).collect()),
                _ => None,
            })
            .expect("Liste");
        assert_eq!(names, ["a.txt", "Unter"]);
        let dir = std::env::temp_dir().join(format!("transfer-davsession-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        w.handle(Cmd::Job(Job { id: 1, dir: Direction::Download, local: dir.join("a.txt"), remote: "/a.txt".into(), is_dir: false, size: 10 }, prefs()));
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "hallo welt");
        std::fs::write(dir.join("hoch.txt"), "hoch").unwrap();
        w.handle(Cmd::Job(Job { id: 2, dir: Direction::Upload, local: dir.join("hoch.txt"), remote: "/hoch.txt".into(), is_dir: false, size: 4 }, prefs()));
        w.handle(Cmd::Op { id: 3, path: "/a.txt".into(), op: QueueOp::Rename("/b.txt".into()) });
        w.handle(Cmd::Op { id: 4, path: "/b.txt".into(), op: QueueOp::Delete { is_dir: false } });
        let done: Vec<(u64, bool, String)> = rx
            .try_iter()
            .filter_map(|e| match e {
                Event::JobDone { id, ok, msg } => Some((id, ok, msg)),
                _ => None,
            })
            .collect();
        assert!(done.iter().all(|(_, ok, _)| *ok), "{done:?}");
        let s = seen.lock().unwrap();
        for m in ["PUT", "MOVE", "DELETE"] {
            assert!(s.iter().any(|q| q.method == m), "{m} fehlt");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_names_never_leave_the_target_folder() {
        // auf Unix-Servern sind \ und : normale Zeichen im Namen
        assert_eq!(local_name(r"..\..\AppData\Roaming\Startup\x.bat"), ".._.._AppData_Roaming_Startup_x.bat");
        assert_eq!(local_name(r"C:\Windows\evil.dll"), "C__Windows_evil.dll");
        assert_eq!(local_name("datei.txt:stream"), "datei.txt_stream");
        assert_eq!(local_name("a/b"), "a_b");
        for n in ["COM1", "lpt9.txt", "COM\u{b9}", "LPT\u{b3}.log", "conin$", "CONOUT$.x", "nul .txt"] {
            assert_eq!(local_name(n), format!("_{n}"));
        }
        assert_eq!(local_name("COMX"), "COMX");
        assert_eq!(local_name("com12"), "com12");
        assert_eq!(local_name(".."), "__");
        assert_eq!(local_name("."), "_");
        assert_eq!(local_name(""), "_");
        assert_eq!(local_name("..."), "___", "Windows schneidet Punkte am Ende ab");
        assert_eq!(local_name("name. "), "name__");
        assert_eq!(local_name("NUL"), "_NUL");
        assert_eq!(local_name("con.txt"), "_con.txt");
        assert_eq!(local_name("zeile\r\numbruch"), "zeile__umbruch");
        assert_eq!(local_name("Größe ok.txt"), "Größe ok.txt", "normale Namen bleiben");
        assert_eq!(local_name(".bashrc"), ".bashrc");
        let base = Path::new(r"D:\Downloads");
        for evil in [r"..\x", r"C:\x", "..", r"\\server\share\x", "a:b"] {
            let p = base.join(local_name(evil));
            assert_eq!(p.parent(), Some(base), "{evil} -> {}", p.display());
        }
    }

    fn fe(name: &str, is_dir: bool, size: u64) -> FileEntry {
        FileEntry { name: name.into(), is_dir, size, ..Default::default() }
    }

    #[test]
    fn exists_prompt_waits_for_the_answer_and_keeps_for_all() {
        use crate::exists::{Act, DirRules};
        let (tx, rx) = std::sync::mpsc::channel();
        let emit = Emit { tx, ctx: egui::Context::default() };
        let mut w = Worker::new(emit, Abort::default());
        let info = || ExistsInfo { name: "a".into(), src: "s".into(), dst: "d".into(), src_size: 1, dst_size: 2, src_date: None, dst_date: None };
        // Oberfläche: antwortet auf die Frage mit "Umbenennen, für alle"
        let ui = std::thread::spawn(move || {
            if let Ok(Event::ExistsAsk { reply, info, .. }) = rx.recv() {
                assert_eq!(info.dst_size, 2);
                reply.send((Act::Rename, true)).unwrap();
            }
            rx
        });
        assert_eq!(w.exists_action(1, &DirRules::always(Act::Ask), info()), Act::Rename);
        let rx = ui.join().unwrap();
        assert_eq!(w.exists_action(1, &DirRules::always(Act::Ask), info()), Act::Rename, "für alle: ohne neue Frage");
        assert!(rx.try_recv().is_err());
        w.ask_all = None;
        assert_eq!(w.exists_action(1, &DirRules::always(Act::Skip), info()), Act::Skip);
    }

    #[test]
    fn queue_ops_round_trip() {
        for op in [QueueOp::Delete { is_dir: false }, QueueOp::Delete { is_dir: true }, QueueOp::Rename("/a/neu name.txt".into()), QueueOp::Move("/ziel".into()), QueueOp::Chmod(0o755), QueueOp::Raw("SITE WHO".into())] {
            assert_eq!(QueueOp::decode(&op.encode()), Some(op.clone()), "{op:?}");
        }
        assert_eq!(QueueOp::decode("chmod:9z"), None);
        assert_eq!(QueueOp::decode("quatsch"), None);
    }

    #[test]
    fn scan_walks_breadth_first_up_to_the_depth() {
        let tree = |p: &str| -> Result<Vec<FileEntry>, String> {
            Ok(match p {
                "/" => vec![fe("a", true, 0), fe("x.txt", false, 5)],
                "/a" => vec![fe("b", true, 0), fe("y", false, 7)],
                "/a/b" => vec![fe("z", false, 9)],
                _ => return Err(format!("unbekannt {p}")),
            })
        };
        let mut seen = Vec::new();
        scan_tree(&["/".to_string()], 0, false, &|| false, &mut |p| tree(p), &mut |p, es| seen.push((p.to_string(), es.len()))).unwrap();
        assert_eq!(seen, [("/".to_string(), 2), ("/a".to_string(), 2), ("/a/b".to_string(), 1)]);
        let mut seen = Vec::new();
        scan_tree(&["/".to_string()], 2, false, &|| false, &mut |p| tree(p), &mut |p, _| seen.push(p.to_string())).unwrap();
        assert_eq!(seen, ["/", "/a"], "Tiefe 2: Start und eine Ebene darunter");
        let mut n = 0;
        scan_tree(&["/".to_string()], 0, false, &|| true, &mut |p| tree(p), &mut |_, _| n += 1).unwrap();
        assert_eq!(n, 0, "Abbruch vor dem ersten Ordner");
    }

    #[test]
    fn folder_cache_hits_expires_and_forgets() {
        let t0 = Instant::now();
        let e = vec![FileEntry { name: "a".into(), ..Default::default() }];
        let mut c = DirCache::new(true, Some(Duration::from_secs(60)));
        assert!(c.get("/pub", t0).is_none());
        c.put("/pub", e.clone(), "raw".into(), t0);
        assert_eq!(c.get("/pub", t0 + Duration::from_secs(30)).map(|(v, _)| v.len()), Some(1));
        assert!(c.get("/pub", t0 + Duration::from_secs(61)).is_none(), "abgelaufen");
        c.put("/pub", e.clone(), "raw".into(), t0);
        c.invalidate("/pub");
        assert!(c.get("/pub", t0).is_none(), "vergessen");
        let mut off = DirCache::new(false, None);
        off.put("/pub", e, "raw".into(), t0);
        assert!(off.get("/pub", t0).is_none(), "aus: nie aus dem Cache");
    }

    #[test]
    fn smart_mode_sends_binary_content_binary() {
        assert!(!looks_binary(b"Hallo Welt\r\nZeile 2\n"));
        assert!(looks_binary(b"PK\x03\x04\x00\x00"));
        assert!(!looks_binary(b""));
    }

    #[test]
    fn linked_folders_only_with_follow_links() {
        let link = FileEntry { name: "l".into(), is_dir: true, is_link: true, ..Default::default() };
        let dir = FileEntry { name: "d".into(), is_dir: true, ..Default::default() };
        assert!(skip_link(&link, false));
        assert!(!skip_link(&link, true));
        assert!(!skip_link(&dir, false));
    }
    use std::io::{BufRead, BufReader, Write};

    /// Mini-Server, der jeden Befehl mitschreibt; PASV meldet Port 4660 (18,52).
    fn recorder() -> (u16, Arc<Mutex<Vec<String>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut rd = BufReader::new(c.try_clone().unwrap());
            c.write_all(b"220 hi\r\n").unwrap();
            let mut line = String::new();
            while rd.read_line(&mut line).unwrap_or(0) > 0 {
                let cmd = line.trim().to_string();
                line.clear();
                seen2.lock().unwrap().push(cmd.clone());
                let reply = match cmd.split(' ').next().unwrap_or("") {
                    "USER" => "331 pass",
                    "PASS" => "230 ok",
                    "PWD" => "257 \"/\"",
                    "PASV" => "227 Entering Passive Mode (127,0,0,1,18,52)",
                    _ => "200 ok",
                };
                c.write_all(format!("{reply}\r\n").as_bytes()).unwrap();
            }
        });
        (port, seen)
    }

    fn connect(port: u16) -> Ftp {
        let o = FtpOptions {
            tw: crate::ftp::Tweaks { no_feat: true, ..Default::default() },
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

    /// Übergabe zwischen Quelle und Ziel; gibt die Befehle beider Server zurück.
    fn handshake(src_pasv: bool) -> (Vec<String>, Vec<String>) {
        let (ps, ss) = recorder();
        let (pd, sd) = recorder();
        let (mut fs, mut fd) = (connect(ps), connect(pd));
        let (to_dest, from_src) = channel();
        let (to_src, from_dest) = channel();
        let t = std::thread::spawn(move || fxp_handshake(&mut fd, !src_pasv, &to_src, &from_src).map_err(|e| e.to_string()));
        fxp_handshake(&mut fs, src_pasv, &to_dest, &from_dest).unwrap();
        t.join().unwrap().unwrap();
        let after = |v: &Arc<Mutex<Vec<String>>>| v.lock().unwrap().iter().skip_while(|c| *c != "PWD").skip(1).cloned().collect::<Vec<_>>();
        (after(&ss), after(&sd))
    }

    #[test]
    fn fxp_source_passive_by_default() {
        let (src, dst) = handshake(true);
        assert_eq!(src, ["PASV"]);
        assert_eq!(dst, ["PORT 127,0,0,1,18,52"]);
    }

    #[test]
    fn fxp_roles_can_be_swapped() {
        let (src, dst) = handshake(false);
        assert_eq!(src, ["PORT 127,0,0,1,18,52"]);
        assert_eq!(dst, ["PASV"]);
    }
}
