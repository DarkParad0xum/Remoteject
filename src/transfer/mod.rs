//! Dateitransfer im Tab (SFTP, FTP, FTPS, WebDAV). Die Protokolle kommen aus `transfer_core`
//! (vendor/transfer-core), hier stehen Ablauf und Zustand einer Sitzung: Anmeldung, Rückfragen,
//! Warteschlange, Bearbeiten. Gezeichnet wird in `view`, gefragt in `dialogs::transfer`.
//!
//! Eine Sitzung hat zwei Verbindungen zum Server: eine zum Blättern und, ab der ersten Übertragung,
//! eine zum Übertragen. So bleiben die Ordner bedienbar, während eine große Datei läuft. Lässt der
//! Server keine zweite zu, läuft alles über die erste.

pub mod drag;
pub mod editor;
#[cfg(test)]
pub mod livetest;
pub mod text;
pub mod view;

use crate::i18n::{t, tf};
use crate::model::{Protocol, ProtoSettings, PuttyProto, PuttySettings, TransferProto, TransferSettings};
use crate::session::LaunchSpec;
use crate::term::key::KeyFile;
use editor::{Editor, Target};
use transfer_core::exists::{Act, DateCmp, DirRules, Rule, SizeCmp};
use transfer_core::files::FileEntry;
use transfer_core::remote::{self, Cmd, ConnectSpec, Direction, Event, ExistsInfo, Job, LogKind, SessionHandle, SshTrust, TransferPrefs, TrustRequest};
use transfer_core::sites::{ConnType, Site};
use transfer_core::sshkeys::{files::WinFs, known_hosts};
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};

/// Zeilen im Protokoll eines Tabs
const LOG_MAX: usize = 2000;
/// Fertige Einträge, die in der Warteschlange stehen bleiben
const DONE_MAX: usize = 300;
/// Vorsatz der Verbindungskennung bei "Dateien öffnen": gehört zu keiner Verbindung der Datenbank,
/// damit "Verbinden", "Trennen" und die Verbindungszeit des Terminals davon unberührt bleiben
pub const FILES_ID: &str = "FILES-";

/// Kennung der Sitzung "Terminal in diesem Ordner", davor wie bei `FILES_ID`
pub const SHELL_ID: &str = "SHELL-";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Local,
    Remote,
}

/// Worauf die Sitzung wartet
pub enum Question {
    /// Benutzer und Kennwort. `failed`: die Meldung zur gescheiterten Anmeldung
    Login { failed: Option<String> },
    /// Unbekannter oder geänderter Schlüssel bzw. Zertifikat. `old`: bisher gemerkt
    Trust { req: TrustRequest, changed: bool },
    /// Datei gibt es schon
    Exists { info: Box<ExistsInfo>, reply: mpsc::Sender<(Act, bool)> },
    /// Eine zum Bearbeiten geöffnete Datei wurde gespeichert
    Upload { edit: u64, name: String },
}

#[derive(Debug, PartialEq)]
pub enum Step {
    Connected,
    Ended { text: Option<String> },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// Wartet auf Anmeldedaten oder den nächsten `poll`
    Idle,
    /// Schlüssel wird vorbereitet (eigener Thread)
    Preparing,
    Connecting,
    Connected,
    Ended(Option<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ItemState {
    Waiting,
    Running,
    Done,
    Skipped,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Item {
    pub id: u64,
    pub dir: Direction,
    pub local: PathBuf,
    pub remote: String,
    pub is_dir: bool,
    pub size: u64,
    pub state: ItemState,
    /// Datei, die gerade läuft (bei Ordnern eine nach der anderen)
    pub file: String,
    pub done: u64,
    pub total: u64,
    /// Bytes je Sekunde
    pub speed: f64,
    /// Es ist schon etwas übertragen: beim nächsten Anlauf dort weitermachen
    begun: bool,
    tries: u8,
    skipped: bool,
    /// Zum Bearbeiten geholt oder nach dem Bearbeiten hochgeladen: Kennung in `edits`
    edit: Option<u64>,
    mark: Option<(Instant, u64)>,
}

impl Item {
    pub fn name(&self) -> String {
        match self.dir {
            Direction::Download => self.remote.rsplit('/').next().unwrap_or(&self.remote).to_string(),
            Direction::Upload => self.local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        }
    }
}

/// Zum Bearbeiten geöffnete Datei
struct Edit {
    id: u64,
    local: PathBuf,
    remote: String,
    /// Stand, der zuletzt geholt oder hochgeladen wurde
    stamp: Option<(SystemTime, u64)>,
    /// Neuer Stand, zu dem gerade gefragt wird oder der hochgeladen wird
    pending: Option<(SystemTime, u64)>,
    /// "Immer hochladen"
    auto: bool,
    looked: Instant,
    /// Im eingebauten Editor offen: hochgeladen wird mit dem Speichern, ohne Frage
    inside: bool,
    /// Gespeichert, während der vorige Stand noch hochgeladen wird
    outbox: Option<Vec<u8>>,
    /// Letztes Hochladen: gelungen oder nicht
    sent: Option<bool>,
}

/// Cursor auf der Zeile "Übergeordnetes Verzeichnis". Kein Eintrag heißt so, die Listen lassen ".." weg.
pub const PARENT: &str = "..";

/// Eine Seite: Ordner, Einträge, Auswahl
pub struct PaneState {
    pub path: String,
    pub entries: Arc<Vec<FileEntry>>,
    pub selected: BTreeSet<String>,
    /// Zuletzt gewählter Name: Anfang für Umschalt und Pfeiltasten
    pub cursor: Option<String>,
    pub sort: (usize, bool),
    pub loading: bool,
    pub error: Option<String>,
    /// Text der Adresszeile
    pub address: String,
    /// Versteckte Einträge bleiben unsichtbar, dann wählt sie auch nichts aus
    pub hide_hidden: bool,
    /// Nach dem Laden diesen Eintrag wählen (umbenannt, neu, Ordner darüber)
    want: Option<String>,
}

impl Default for PaneState {
    fn default() -> Self {
        PaneState { path: String::new(), entries: Arc::default(), selected: BTreeSet::new(), cursor: None, sort: (0, true), loading: false, error: None, address: String::new(), hide_hidden: false, want: None }
    }
}

impl PaneState {
    fn fill(&mut self, path: String, entries: Vec<FileEntry>) {
        let same = self.path == path;
        let below = (!same && !path.is_empty()).then(|| child_towards(&path, &self.path)).flatten();
        self.entries = Arc::new(entries);
        self.sort_entries();
        self.address = path.clone();
        self.path = path;
        self.loading = false;
        self.error = None;
        if same {
            let names: BTreeSet<&str> = self.entries.iter().map(|e| e.name.as_str()).collect();
            self.selected.retain(|n| names.contains(n.as_str()));
        } else {
            self.selected.clear();
            self.cursor = None;
        }
        if let Some(n) = self.want.take().or(below).filter(|n| self.entries.iter().any(|e| e.name == *n)) {
            self.selected = BTreeSet::from([n.clone()]);
            self.cursor = Some(n);
        }
    }

    pub fn shows(&self, e: &FileEntry) -> bool {
        !(self.hide_hidden && e.hidden)
    }

    pub fn set_hide_hidden(&mut self, on: bool) {
        self.hide_hidden = on;
        let gone: Vec<String> = self.entries.iter().filter(|e| !self.shows(e)).map(|e| e.name.clone()).collect();
        self.selected.retain(|n| !gone.contains(n));
    }

    /// Steht der Cursor auf "Übergeordnetes Verzeichnis"?
    pub fn on_parent(&self) -> bool {
        self.selected.is_empty() && self.cursor.as_deref() == Some(PARENT)
    }

    /// Ordner immer vor Dateien
    pub fn sort_entries(&mut self) {
        let (col, asc) = self.sort;
        Arc::make_mut(&mut self.entries).sort_by(|a, b| {
            let o = match col {
                1 => a.size.cmp(&b.size),
                2 => a.modified.cmp(&b.modified),
                3 => a.attrib.cmp(&b.attrib),
                4 => (&a.owner, &a.group).cmp(&(&b.owner, &b.group)),
                _ => std::cmp::Ordering::Equal,
            };
            let o = o.then_with(|| crate::app::natural_cmp(&a.name.to_lowercase(), &b.name.to_lowercase()));
            b.is_dir.cmp(&a.is_dir).then(if asc { o } else { o.reverse() })
        });
    }

    pub fn chosen(&self) -> Vec<FileEntry> {
        self.entries.iter().filter(|e| self.selected.contains(&e.name)).cloned().collect()
    }
}

/// Liegt `below` unter `dir`, der Name des Eintrags in `dir`, der dorthin führt: nach "Ordner
/// darüber" ist der verlassene Ordner gewählt.
fn child_towards(dir: &str, below: &str) -> Option<String> {
    let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_string();
    let rest = norm(below).strip_prefix(&format!("{}/", norm(dir)))?.to_string();
    rest.split('/').next().filter(|s| !s.is_empty()).map(str::to_string)
}

/// Verbindung zum Übertragen
enum Xfer {
    None,
    Connecting(SessionHandle),
    Ready(SessionHandle),
    /// Der Server lässt keine zweite zu: die erste überträgt mit
    Shared,
}

type LocalList = (u64, String, Result<Vec<FileEntry>, String>);
type Prepared = Result<Option<KeyFile>, String>;
type Loaded = (PathBuf, Result<(Vec<u8>, Option<(SystemTime, u64)>), String>);

pub struct TransferTab {
    /// Unterscheidet die Verbindungen einer Sitzung ("Neu verbinden"), für offene Dialoge
    pub serial: u64,
    spec: LaunchSpec,
    pub settings: TransferSettings,
    host: String,
    port: u16,
    user: String,
    password: zeroize::Zeroizing<String>,
    /// Im Dialog eingegeben: dann gilt nur das Kennwort, nicht mehr der hinterlegte Schlüssel
    typed: bool,
    pub phase: Phase,
    pub question: Option<Question>,
    /// Stand von `App::dialog_stand`, zu dem die Frage zuletzt gestellt wurde
    pub asked: Option<(u64, u64)>,
    prepare: Option<mpsc::Receiver<Prepared>>,
    key: Option<KeyFile>,
    main: Option<SessionHandle>,
    xfer: Xfer,
    /// Bestätigter Fingerabdruck (TLS), und SSH-Schlüssel "nur dieses Mal"
    pub tls_known: Option<String>,
    once: Vec<String>,
    known_hosts: PathBuf,
    pub local: PaneState,
    pub remote: PaneState,
    local_rx: Option<mpsc::Receiver<LocalList>>,
    local_tx: mpsc::Sender<LocalList>,
    local_serial: u64,
    /// Ergebnis einer Dateiaktion auf diesem PC
    ops: Vec<mpsc::Receiver<Result<(), String>>>,
    pub queue: Vec<Item>,
    next_id: u64,
    running: Option<u64>,
    pub paused: bool,
    stop_wanted: bool,
    /// Nach einem Abriss von selbst neu verbunden: seit wann gezählt, wie oft
    relinks: Option<(Instant, u8)>,
    /// Gerade läuft so ein Versuch: die Sitzung gilt weiter als verbunden
    relinking: bool,
    /// "Für alle" bei vorhandenen Dateien, bis die Warteschlange leer ist
    exists_all: Option<Act>,
    edits: Vec<Edit>,
    pub editors: Vec<Editor>,
    /// Editor mit den Tasten, solange nicht woanders hingeklickt wurde
    editor_active: Option<u64>,
    /// Dateien dieses PCs auf dem Weg in den Editor
    loading: Vec<(PathBuf, mpsc::Receiver<Loaded>)>,
    /// Ordner für Dateien zum Bearbeiten, verschwindet mit dem Tab
    work: Option<PathBuf>,
    pub log: VecDeque<(LogKind, String)>,
    /// Meldungen für einen Dialog (Dateiaktion gescheitert)
    pub messages: Vec<String>,
    /// `prepare` ist gelaufen
    pub prepared: bool,
    /// Schließen trotz offener Übertragungen ist bestätigt
    pub drop_ok: bool,
    closed: Option<bool>,
    pub view: view::ViewState,
    ctx: egui::Context,
}

/// Host und Port: ein Port im Ziel geht vor, ein Schema davor ("sftp://") stört nicht.
fn endpoint(target: &str, port: u16) -> (String, u16) {
    let rest = target.trim().split_once("://").map_or(target.trim(), |(_, r)| r);
    let rest = rest.split('/').next().unwrap_or(rest);
    let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
    let (host, p) = crate::target::split_port(rest);
    (host, p.unwrap_or(port))
}

/// Aus einer SSH-Verbindung die Angaben für "Dateien öffnen": SFTP mit deren Port und Anmeldung.
/// `None`, wenn die Verbindung kein SSH ist.
pub fn files_spec(spec: &LaunchSpec) -> Option<LaunchSpec> {
    let ProtoSettings::Putty(p) = &spec.settings else { return None };
    if p.proto != PuttyProto::Ssh {
        return None;
    }
    let mut s = spec.clone();
    s.settings = ProtoSettings::Transfer(TransferSettings { port: if p.port == 0 { 22 } else { p.port }, compression: p.compression, ..Default::default() });
    s.protocol = Protocol::Sftp;
    s.conn_id = format!("{FILES_ID}{}", spec.conn_id);
    Some(s)
}

fn conn_type(p: TransferProto) -> ConnType {
    match p {
        TransferProto::Sftp => ConnType::Sftp,
        TransferProto::Ftp => ConnType::Ftp,
        TransferProto::Ftpes => ConnType::FtpAuthTls,
        TransferProto::Ftps => ConnType::FtpImplicit,
        TransferProto::WebDav => ConnType::WebDav,
        TransferProto::WebDavs => ConnType::WebDavs,
    }
}

/// `%NAME%` durch die Umgebungsvariable ersetzen
fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some((before, after)) = rest.split_once('%') {
        out.push_str(before);
        match after.split_once('%') {
            Some((name, tail)) if !name.is_empty() && std::env::var(name).is_ok() => {
                out.push_str(&std::env::var(name).unwrap_or_default());
                rest = tail;
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

/// `.ssh` des Benutzers. Tests und Fotos sehen nie das echte Profil.
fn ssh_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("REMOTEJECT_REMEMBER_DIR") {
        return PathBuf::from(d).join("ssh");
    }
    if cfg!(test) {
        return std::env::temp_dir().join(format!("rdpm-transfer-ssh-{}", std::process::id()));
    }
    PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".ssh")
}

fn default_keys() -> Vec<PathBuf> {
    ["id_ed25519", "id_ecdsa", "id_rsa"].iter().map(|n| ssh_dir().join(n)).filter(|p| p.is_file()).collect()
}

/// Was Windows ausführen statt öffnen würde. Vom Server geholt darf das nie passieren.
#[derive(Debug, PartialEq)]
enum Opener {
    System,
    Notepad,
    Refused,
}

fn opener(name: &str) -> Opener {
    const TEXT: &[&str] = &["bat", "cmd", "vbs", "vbe", "js", "jse", "wsf", "wsh", "ps1", "psm1", "psd1", "ps1xml", "reg", "inf", "url", "sh", "conf", "cfg", "ini", "env", "service", "py", "pyw", "pl", "rb", "yml", "yaml", "sct", "hta", "scf", "rdp"];
    const PROGRAM: &[&str] = &[
        "exe", "com", "scr", "pif", "msi", "msp", "mst", "msc", "cpl", "jar", "lnk", "dll", "application", "appref-ms", "appx", "appxbundle", "msix", "msixbundle", "appinstaller", "gadget", "chm", "hlp", "xll", "iso", "img", "vhd", "vhdx",
        "settingcontent-ms", "library-ms", "search-ms", "diagcab", "diagpkg", "diagcfg", "theme", "themepack", "deskthemepack", "website", "ade", "adp", "mde", "accde", "msh", "msh1", "msh2", "msh1xml", "msh2xml", "mshxml", "psc1", "wsc", "jnlp",
        "searchconnector-ms", "iqy", "oqy", "rqy", "slk", "msu", "xbap", "vsto", "ws", "shb", "shs", "pyz", "pyzw", "pyc", "udl", "rdg", "one",
    ];
    // Punkte und Leerzeichen am Ende schneidet Windows ab
    let name = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    match name.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() => {
            if PROGRAM.contains(&e) {
                Opener::Refused
            } else if TEXT.contains(&e) {
                Opener::Notepad
            } else {
                Opener::System
            }
        }
        // Ohne Endung (Dockerfile, .bashrc) kennt Windows kein Programm
        _ => Opener::Notepad,
    }
}

/// Bekannte Dateiarten ohne Text: gar nicht erst in den Editor holen
fn known_binary(name: &str) -> bool {
    const BINARY: &[&str] = &[
        "zip", "7z", "rar", "gz", "tgz", "bz2", "tbz", "xz", "txz", "zst", "tar", "cab", "deb", "rpm", "jpg", "jpeg", "png", "gif", "bmp", "ico", "webp", "tif", "tiff", "heic", "avif", "psd", "ai", "pdf", "rtf", "doc", "docx", "docm", "xls", "xlsx", "xlsm", "xlsb", "ppt",
        "pptx", "odt", "ods", "odp", "vsd", "vsdx", "msg", "pst", "mp3", "wav", "ogg", "flac", "m4a", "aac", "mp4", "mkv", "avi", "mov", "wmv", "webm", "ttf", "otf", "woff", "woff2", "eot", "db", "db3", "sqlite", "mdb", "accdb", "bin", "so", "o", "pyc", "class", "vmdk",
        "qcow2", "pfx", "p12", "rdpdb",
    ];
    name.rsplit_once('.').is_some_and(|(stem, e)| !stem.is_empty() && BINARY.contains(&e.to_ascii_lowercase().as_str()))
}

fn stamp_of(p: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.modified().ok()?, m.len()))
}

fn next_serial() -> u64 {
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl TransferTab {
    /// Sitzung, die noch nicht verbunden ist; `None`, wenn es kein Dateitransfer ist. `local`:
    /// zuletzt benutzter Ordner auf diesem PC.
    pub fn pending(spec: &LaunchSpec, ctx: &egui::Context) -> Option<TransferTab> {
        let ProtoSettings::Transfer(s) = &spec.settings else { return None };
        let (user, password) = spec.login();
        let (host, port) = endpoint(&spec.host, if s.port == 0 { s.proto.default_port() } else { s.port });
        let (local_tx, local_rx) = mpsc::channel();
        let mut tab = TransferTab {
            serial: next_serial(),
            spec: spec.clone(),
            settings: s.clone(),
            host,
            port,
            user: user.trim().to_string(),
            password: zeroize::Zeroizing::new(password),
            typed: false,
            phase: Phase::Idle,
            question: None,
            asked: None,
            prepare: None,
            key: None,
            main: None,
            xfer: Xfer::None,
            tls_known: None,
            once: Vec::new(),
            known_hosts: ssh_dir().join("known_hosts"),
            local: PaneState { hide_hidden: true, ..Default::default() },
            remote: PaneState::default(),
            local_rx: Some(local_rx),
            local_tx,
            local_serial: 0,
            ops: Vec::new(),
            queue: Vec::new(),
            next_id: 1,
            running: None,
            paused: false,
            stop_wanted: false,
            relinks: None,
            relinking: false,
            exists_all: None,
            edits: Vec::new(),
            editors: Vec::new(),
            editor_active: None,
            loading: Vec::new(),
            work: None,
            log: VecDeque::new(),
            messages: Vec::new(),
            prepared: false,
            drop_ok: false,
            closed: None,
            view: view::ViewState::default(),
            ctx: ctx.clone(),
        };
        if tab.login_missing() {
            tab.ask(Question::Login { failed: None });
        }
        Some(tab)
    }

    /// Reicht das Hinterlegte für einen Versuch? SFTP versucht es ohne Kennwort mit dem SSH-Agent.
    fn login_missing(&self) -> bool {
        let anonymous = self.settings.anonymous && self.settings.proto != TransferProto::Sftp;
        !anonymous && (self.user.is_empty() || (self.settings.proto != TransferProto::Sftp && self.password.is_empty()))
    }

    fn has_key(&self) -> bool {
        let e = &self.spec.cred_extra;
        !self.typed && if e.ssh_key_embedded { !e.ssh_key_data.is_empty() } else { !e.ssh_key.trim().is_empty() }
    }

    /// Steckt im Kennwort ein Einmalcode? Von Hand eingegeben lässt sich das nicht erkennen.
    fn one_time(&self) -> bool {
        let e = &self.spec.cred_extra;
        !self.typed && !self.has_key() && e.otp_mode != crate::otp::MODE_FIELD && crate::otp::current_code(&e.otp_secret).is_some()
    }

    pub fn host_id(&self) -> String {
        format!("{}:{}", self.host.to_lowercase(), self.port)
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    fn ask(&mut self, q: Question) {
        self.question = Some(q);
        self.asked = None;
    }

    pub fn connected(&self) -> bool {
        self.phase == Phase::Connected
    }

    /// Meldung zum Ende mit Fehler, für den Tab
    pub fn failure_text(&self) -> Option<&str> {
        match &self.phase {
            Phase::Ended(Some(t)) if self.closed.is_none() => Some(t),
            _ => None,
        }
    }

    fn note(&mut self, kind: LogKind, text: String) {
        // Zeilenumbrüche vom Server zerrissen die Liste
        for l in text.lines().filter(|l| !l.trim().is_empty()) {
            self.log.push_back((kind, l.chars().take(2000).collect()));
        }
        while self.log.len() > LOG_MAX {
            self.log.pop_front();
        }
    }

    /// Was aus `databases.json` kommt: bestätigtes Zertifikat und zuletzt benutzter Ordner
    pub fn prepare(&mut self, tls_known: Option<String>, last_dir: Option<&str>) {
        self.prepared = true;
        self.tls_known = tls_known;
        self.open_local_start(last_dir);
    }

    // ---- Verbinden -------------------------------------------------------------

    fn start(&mut self) {
        self.main = None;
        if !self.typed {
            // Mit OTP hängt am Hinterlegten ein Code: für jede Anmeldung der gerade gültige
            let (user, password) = self.spec.login();
            self.user = user.trim().to_string();
            self.password = zeroize::Zeroizing::new(password);
        }
        // Ein Einmalcode gilt einmal, die zweite Anmeldung scheiterte und zählte als Fehlversuch
        self.xfer = if self.one_time() { Xfer::Shared } else { Xfer::None };
        if self.settings.proto != TransferProto::Sftp || !self.has_key() {
            self.key = None;
            self.phase = Phase::Connecting;
            self.connect();
            return;
        }
        // Schlüssel umwandeln kostet Zeit (bcrypt) und liest Dateien: eigener Thread
        let (extra, pass) = (self.spec.cred_extra.clone(), zeroize::Zeroizing::new(self.spec.password.clone()));
        let (tx, rx) = mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::term::key::key_for_ssh(&extra, &pass));
            ctx.request_repaint();
        });
        self.prepare = Some(rx);
        self.phase = Phase::Preparing;
    }

    fn connect(&mut self) {
        let h = remote::spawn(self.ctx.clone());
        let _ = h.tx.send(Cmd::Connect(self.connect_spec()));
        self.main = Some(h);
    }

    fn connect_spec(&self) -> ConnectSpec {
        let s = &self.settings;
        let anonymous = s.anonymous && s.proto != TransferProto::Sftp;
        let mut site = Site {
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone(),
            pass: self.password.to_string(),
            anonymous,
            login_type: u8::from(!anonymous),
            // Nach einer Unterbrechung zurück in den Ordner, der offen war
            remote_path: if self.remote.path.is_empty() { s.remote_dir.trim().to_string() } else { self.remote.path.clone() },
            passive: Some(!s.active),
            dav_root: s.dav_root.trim().to_string(),
            ..Default::default()
        };
        site.set_conn_type(conn_type(s.proto));
        if anonymous {
            site.pass.clear();
        }
        if let Some(k) = &self.key {
            // Mit Schlüssel geht das hinterlegte Kennwort nur als dessen Passphrase, nie an den Server
            site.key_file = k.path().display().to_string();
            site.key_pass = k.passphrase().to_string();
            site.pass.clear();
        }
        ConnectSpec {
            site,
            timeout: 20,
            retries: 0,
            retry_delay: 3,
            keepalive: s.keepalive as u64,
            ka_cmd: "NOOP".into(),
            ka_stop: 0,
            passive_default: true,
            tweaks: transfer_core::ftp::Tweaks {
                // Server hinter NAT nennen oft ihre interne Adresse: Daten immer dorthin, wo die
                // Steuerverbindung steht. Schützt auch davor, zu fremden Zielen geschickt zu werden
                site_ip_pasv: true,
                stall: Some(Duration::from_secs(60)),
                charset: transfer_core::charset::Charset::from_index(s.charset as usize),
                ..Default::default()
            },
            cache_on: false,
            cache_expire: None,
            cache_refresh: true,
            sftp_algos: transfer_core::algos::Algos { compress: s.compression, ..Default::default() },
            sftp_compress_not_lan: false,
            sftp_default_keys: default_keys(),
            email: "anonymous@example.com".into(),
            trusted: self.tls_known.iter().cloned().collect(),
            ssh_trust: SshTrust { known: self.known_hosts.clone(), once: self.once.clone(), ..Default::default() },
        }
    }

    /// Antwort auf die Anmeldefrage. Gilt nur für diese Sitzung.
    pub fn set_login(&mut self, user: &str, password: &str) {
        self.user = user.trim().to_string();
        self.password = zeroize::Zeroizing::new(password.to_string());
        self.typed = !password.is_empty();
        if matches!(self.question, Some(Question::Login { .. })) {
            self.question = None;
            self.asked = None;
        }
        self.phase = Phase::Idle;
    }

    /// Fingerabdruck angenommen. SSH: in known_hosts merken. TLS merkt sich der Dialog in
    /// `databases.json`.
    pub fn trust(&mut self) {
        let Some(Question::Trust { req, .. }) = self.question.take() else { return };
        self.asked = None;
        match &req.host_key {
            Some(k) => {
                self.once.push(k.sha256.clone());
                let dir = self.known_hosts.parent().map(Path::to_path_buf).unwrap_or_default();
                let saved = std::fs::create_dir_all(&dir).map_err(|e| e.to_string()).and_then(|()| known_hosts::learn(&WinFs, &self.known_hosts, k));
                if let Err(e) = saved {
                    self.messages.push(tf("Der Schlüssel gilt für diese Sitzung, ließ sich aber nicht merken: {}", "The key is accepted for this session but could not be stored: {}", &[&e]));
                }
            }
            None => self.tls_known = Some(req.fingerprint.clone()),
        }
        self.phase = Phase::Idle;
    }

    pub fn reconnect(&mut self) {
        self.stop_handles();
        self.serial = next_serial();
        self.closed = None;
        self.question = None;
        self.asked = None;
        self.prepare = None;
        self.phase = Phase::Idle;
        self.requeue_running();
        for i in &mut self.queue {
            i.tries = 0;
        }
        self.relinking = false;
        if self.login_missing() {
            self.ask(Question::Login { failed: None });
        }
    }

    fn stop_handles(&mut self) {
        let mut all: Vec<SessionHandle> = self.main.take().into_iter().collect();
        if let Xfer::Connecting(h) | Xfer::Ready(h) = std::mem::replace(&mut self.xfer, Xfer::None) {
            all.push(h);
        }
        for h in all {
            h.abort.stop();
            let _ = h.tx.send(Cmd::Disconnect);
        }
    }

    /// Vom Benutzer geschlossen. Das Ende meldet der nächste `poll`.
    pub fn close(&mut self) {
        if self.closed.is_some() {
            return;
        }
        self.closed = Some(false);
        self.question = None;
        self.stop_handles();
        self.key = None;
        self.phase = Phase::Ended(None);
        self.edits.clear();
        self.editors.clear();
        self.loading.clear();
        if let Some(d) = self.work.take() {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// Was beim Schließen verloren ginge, für die Rückfrage
    pub fn unfinished(&self) -> Option<String> {
        if self.closed.is_some() {
            return None;
        }
        let open = self.queue.iter().filter(|i| matches!(i.state, ItemState::Waiting | ItemState::Running)).count();
        let typed: Vec<&str> = self.editors.iter().filter(|e| e.modified()).map(|e| e.title.as_str()).collect();
        let edited = self.edits.iter().filter(|e| e.pending.is_some() || e.outbox.is_some() || stamp_of(&e.local).is_some_and(|s| e.stamp.is_some_and(|o| o != s))).count();
        let mut v = Vec::new();
        if open > 0 {
            v.push(if open == 1 { t("Eine Übertragung ist noch nicht fertig.", "One transfer is not finished.").to_string() } else { tf("{} Übertragungen sind noch nicht fertig.", "{} transfers are not finished.", &[&open.to_string()]) });
        }
        if edited > 0 {
            v.push(t("Bearbeitete Dateien sind noch nicht hochgeladen.", "Edited files have not been uploaded yet.").to_string());
        }
        if !typed.is_empty() {
            v.push(tf("Im Editor noch nicht gespeichert: {}", "Not saved in the editor yet: {}", &[&typed.join(", ")]));
        }
        (!v.is_empty()).then(|| v.join("\n"))
    }

    // ---- Ereignisse ------------------------------------------------------------

    /// Einmal je Bild
    pub fn poll(&mut self) -> Vec<Step> {
        if let Some(told) = &mut self.closed {
            return if std::mem::replace(told, true) { Vec::new() } else { vec![Step::Ended { text: None }] };
        }
        let mut steps = Vec::new();
        self.poll_local();
        if self.phase == Phase::Idle && self.question.is_none() {
            self.start();
        }
        if let Some(rx) = &self.prepare {
            match rx.try_recv() {
                Ok(Ok(k)) => {
                    self.key = k;
                    self.prepare = None;
                    self.phase = Phase::Connecting;
                    self.connect();
                }
                Ok(Err(e)) => {
                    self.prepare = None;
                    steps.push(self.end(e));
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.prepare = None;
                    steps.push(self.end(t("Der SSH-Schlüssel ließ sich nicht lesen.", "The SSH key could not be read.").into()));
                }
            }
        }
        let events: Vec<Event> = self.main.as_ref().map(|h| h.rx.try_iter().collect()).unwrap_or_default();
        for e in events {
            self.main_event(e, &mut steps);
        }
        let events: Vec<Event> = match &self.xfer {
            Xfer::Connecting(h) | Xfer::Ready(h) => h.rx.try_iter().collect(),
            _ => Vec::new(),
        };
        for e in events {
            self.xfer_event(e);
        }
        if self.connected() {
            self.check_edits();
            self.pump();
        }
        steps
    }

    fn end(&mut self, text: String) -> Step {
        self.question = None;
        self.stop_handles();
        self.requeue_running();
        self.relinking = false;
        self.remote.loading = false;
        self.phase = Phase::Ended(Some(text.clone()));
        Step::Ended { text: Some(text) }
    }

    /// Server trennen im Leerlauf, WLAN setzt aus: dann still neu verbinden. Höchstens dreimal in fünf
    /// Minuten, und nie mit einem Einmalcode oder mitten im Aufbau.
    fn may_relink(&self) -> bool {
        let often = self.relinks.is_some_and(|(at, n)| n >= 3 && at.elapsed() < Duration::from_secs(300));
        self.connected() && !often && !self.one_time()
    }

    fn relink(&mut self) {
        self.relinks = match self.relinks {
            Some((at, n)) if at.elapsed() < Duration::from_secs(300) => Some((at, n + 1)),
            _ => Some((Instant::now(), 1)),
        };
        self.note(LogKind::Info, t("Die Verbindung ist abgerissen, es wird neu verbunden.", "The connection was lost, reconnecting.").into());
        if matches!(self.question, Some(Question::Exists { .. })) && matches!(self.xfer, Xfer::Shared) {
            self.question = None;
        }
        // Eine eigene Verbindung zum Übertragen läuft weiter und merkt ihren Abriss selbst
        self.main = None;
        if matches!(self.xfer, Xfer::Shared) {
            self.requeue_running();
        }
        self.relinking = true;
        self.remote.loading = false;
        self.phase = Phase::Connecting;
        self.connect();
    }

    fn requeue_running(&mut self) {
        for i in self.queue.iter_mut().filter(|i| i.state == ItemState::Running) {
            i.state = ItemState::Waiting;
        }
        self.running = None;
    }

    fn main_event(&mut self, e: Event, steps: &mut Vec<Step>) {
        match e {
            Event::Connected { cwd } => {
                self.phase = Phase::Connected;
                self.remote.address = cwd;
                self.remote.loading = true;
                if !std::mem::take(&mut self.relinking) {
                    steps.push(Step::Connected);
                }
            }
            Event::Trust(req) => {
                let changed = match &req.host_key {
                    Some(k) => known_hosts::read(&WinFs, &self.known_hosts).map(|text| known_hosts::check(&text, k) != known_hosts::Verdict::Unknown).unwrap_or(false),
                    None => self.tls_known.is_some(),
                };
                self.ask(Question::Trust { req, changed });
            }
            Event::ConnectFailed(why) => {
                self.main = None;
                if matches!(self.question, Some(Question::Trust { .. })) {
                    return;
                }
                self.note(LogKind::Error, why.clone());
                // Ohne hinterlegtes Kennwort haben Agent und Standardschlüssel nicht gereicht
                if self.settings.proto == TransferProto::Sftp && !self.has_key() && self.password.is_empty() && why == transfer_core::i18n::tr("Authentication failed") {
                    self.phase = Phase::Idle;
                    self.ask(Question::Login { failed: None });
                    return;
                }
                steps.push(self.end(why));
            }
            Event::Disconnected if self.may_relink() => self.relink(),
            Event::Disconnected => {
                self.main = None;
                steps.push(self.end(t("Die Verbindung zum Server ist abgerissen.", "The connection to the server was lost.").into()));
            }
            Event::Listing { cwd, entries, .. } => {
                let entries = entries.into_iter().filter(|e| e.name != "." && e.name != "..").collect();
                self.remote.fill(cwd, entries);
            }
            Event::Busy(on) => self.remote.loading = on && self.running.is_none(),
            Event::Error(text) => {
                self.remote.loading = false;
                self.messages.push(text);
            }
            other => self.job_event(other),
        }
    }

    fn xfer_event(&mut self, e: Event) {
        match e {
            Event::Connected { .. } => {
                if let Xfer::Connecting(h) = std::mem::replace(&mut self.xfer, Xfer::None) {
                    self.xfer = Xfer::Ready(h);
                }
            }
            Event::ConnectFailed(why) => {
                self.note(LogKind::Info, tf("Zweite Verbindung nicht möglich ({}), Übertragungen laufen über die erste.", "Second connection not possible ({}), transfers use the first one.", &[&why]));
                self.xfer = Xfer::Shared;
            }
            Event::Disconnected => {
                self.xfer = Xfer::None;
                // Mit der Verbindung fällt ihr Empfänger weg, ein JobDone danach käme nie an
                if let Some(id) = self.running {
                    self.job_done(id, false, t("Die Verbindung zum Server ist abgerissen.", "The connection to the server was lost.").into());
                }
            }
            Event::Listing { .. } | Event::Trust(_) | Event::Busy(_) => {}
            other => self.job_event(other),
        }
    }

    fn job_event(&mut self, e: Event) {
        match e {
            Event::Log(k, text) => self.note(k, text),
            Event::ExistsAsk { info, reply, .. } => self.ask(Question::Exists { info, reply }),
            // Vor dem Beginn abgebrochen: der Auftrag löscht das Zeichen beim Start
            Event::JobStart { .. } if self.stop_wanted => self.abort_running(),
            Event::Progress { id, file, done, total } => {
                if let Some(i) = self.queue.iter_mut().find(|i| i.id == id) {
                    if i.file != file {
                        i.file = file;
                        i.mark = None;
                    }
                    let now = Instant::now();
                    match i.mark {
                        Some((at, was)) if now - at >= Duration::from_millis(700) => {
                            let v = done.saturating_sub(was) as f64 / (now - at).as_secs_f64();
                            i.speed = if i.speed > 0.0 { i.speed * 0.6 + v * 0.4 } else { v };
                            i.mark = Some((now, done));
                        }
                        None => i.mark = Some((now, done)),
                        _ => {}
                    }
                    (i.done, i.total) = (done, total);
                    i.begun |= done > 0;
                }
            }
            Event::Skipped { id, .. } => {
                if let Some(i) = self.queue.iter_mut().find(|i| i.id == id) {
                    i.skipped = true;
                }
            }
            Event::JobDone { id, ok, msg } => self.job_done(id, ok, msg),
            _ => {}
        }
    }

    fn job_done(&mut self, id: u64, ok: bool, msg: String) {
        // Nach einem Abriss ist der Auftrag schon abgeschlossen
        if self.running != Some(id) {
            return;
        }
        self.running = None;
        // Offene Rückfrage gehört zu diesem Auftrag
        if matches!(self.question, Some(Question::Exists { .. })) {
            self.question = None;
        }
        let stopped = std::mem::take(&mut self.stop_wanted);
        let paused = self.paused;
        let Some(i) = self.queue.iter_mut().find(|i| i.id == id) else { return };
        i.speed = 0.0;
        i.mark = None;
        let (dir, edit, local, remote) = (i.dir, i.edit, i.local.clone(), i.remote.clone());
        if ok {
            i.state = if i.skipped && !i.is_dir { ItemState::Skipped } else { ItemState::Done };
            i.done = i.total;
        } else if stopped && paused {
            i.state = ItemState::Waiting;
        } else if !stopped && i.tries < 2 && !matches!(self.xfer, Xfer::Ready(_) | Xfer::Shared) {
            // Die Verbindung ist mittendrin abgerissen: noch einmal, dort weiter
            i.tries += 1;
            i.state = ItemState::Waiting;
        } else {
            i.state = ItemState::Failed(if stopped { t("Abgebrochen", "Cancelled").into() } else { msg.clone() });
        }
        let settled = !matches!(i.state, ItemState::Waiting);
        match (edit, dir) {
            (Some(e), Direction::Download) if ok => self.open_edit(e),
            (Some(e), Direction::Download) if settled => {
                self.edits.retain(|x| x.id != e);
                self.messages.push(tf("{} ließ sich nicht holen: {}", "{} could not be fetched: {}", &[&remote, &msg]));
            }
            (Some(e), Direction::Upload) if settled => {
                if let Some(x) = self.edits.iter_mut().find(|x| x.id == e) {
                    let sent = x.pending.take();
                    if ok {
                        x.stamp = sent.or(x.stamp);
                    }
                    x.sent = Some(ok);
                }
                if !ok {
                    self.messages.push(tf("{} ließ sich nicht hochladen: {}", "{} could not be uploaded: {}", &[&remote, &msg]));
                }
            }
            _ => {}
        }
        if let (Some(e), Direction::Upload) = (edit, dir) {
            if let Err(err) = self.send_edit(e) {
                self.messages.push(err);
            }
            self.forget_edit(e);
        }
        // Ansicht nachziehen, wenn das Ziel gerade offen ist. Auch ein Teil ist schon da
        match dir {
            Direction::Upload if remote::remote_parent(&remote) == self.remote.path => self.refresh(Side::Remote),
            Direction::Download if edit.is_none() && local.parent().is_some_and(|p| p == Path::new(&self.local.path)) => self.refresh(Side::Local),
            _ => {}
        }
        if !self.queue.iter().any(|i| i.state == ItemState::Waiting) {
            self.exists_all = None;
        }
        let done = self.queue.iter().filter(|i| matches!(i.state, ItemState::Done | ItemState::Skipped)).count();
        if done > DONE_MAX {
            if let Some(p) = self.queue.iter().position(|i| matches!(i.state, ItemState::Done | ItemState::Skipped)) {
                self.queue.remove(p);
            }
        }
    }

    // ---- Warteschlange ---------------------------------------------------------

    /// Nächsten Auftrag starten, wenn keiner läuft
    fn pump(&mut self) {
        if self.running.is_some() || self.paused {
            return;
        }
        let Some(i) = self.queue.iter().position(|i| i.state == ItemState::Waiting) else { return };
        let tx = match &self.xfer {
            Xfer::None => {
                let h = remote::spawn(self.ctx.clone());
                let _ = h.tx.send(Cmd::Connect(self.connect_spec()));
                self.xfer = Xfer::Connecting(h);
                return;
            }
            Xfer::Connecting(_) => return,
            Xfer::Ready(h) => h.tx.clone(),
            Xfer::Shared => match &self.main {
                Some(h) => h.tx.clone(),
                None => return,
            },
        };
        let prefs = self.prefs(&self.queue[i]);
        let it = &mut self.queue[i];
        it.state = ItemState::Running;
        it.skipped = false;
        (it.done, it.speed, it.mark) = (0, 0.0, None);
        let job = Job { id: it.id, dir: it.dir, local: it.local.clone(), remote: it.remote.clone(), is_dir: it.is_dir, size: it.size };
        self.running = Some(it.id);
        self.stop_wanted = false;
        if tx.send(Cmd::Job(job, prefs)).is_err() {
            self.running = None;
            self.queue[i].state = ItemState::Waiting;
            self.xfer = Xfer::None;
        }
    }

    fn prefs(&self, i: &Item) -> TransferPrefs {
        let exists = if i.edit.is_some() {
            // Eigene Zwischendatei bzw. die Datei, die gerade bearbeitet wurde
            DirRules::always(Act::Overwrite)
        } else if let Some(a) = self.exists_all {
            DirRules::always(a)
        } else if i.begun && !i.is_dir {
            DirRules::always(Act::Resume)
        } else if i.begun {
            // Ordner nach einer Unterbrechung: was gleich groß und nicht älter ist, kam schon an.
            // Fortsetzen ginge zu weit, eine fremde kleinere Datei würde dabei nur verlängert
            let had = |date| Rule { size: SizeCmp::Equal, date, action: Act::Skip };
            DirRules { rules: vec![had(DateCmp::Older), had(DateCmp::Same)], default: Act::Ask }
        } else {
            DirRules::always(Act::Ask)
        };
        TransferPrefs {
            mode: 1,
            ascii_exts: Vec::new(),
            exists,
            limit_down: self.settings.limit_down as u64,
            limit_up: self.settings.limit_up as u64,
            case: 0,
            check_space: true,
            skip: Vec::new(),
            smart: true,
            // Ein Link auf einen Ordner darüber liefe sonst im Kreis
            follow_links: false,
            rm_empty: false,
        }
    }

    fn push(&mut self, dir: Direction, local: PathBuf, remote: String, is_dir: bool, size: u64, edit: Option<u64>) {
        // Derselbe Auftrag wartet schon
        if self.queue.iter().any(|i| i.dir == dir && i.local == local && i.remote == remote && i.state == ItemState::Waiting) {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.queue.push(Item {
            id,
            dir,
            local,
            remote,
            is_dir,
            size,
            state: ItemState::Waiting,
            file: String::new(),
            done: 0,
            total: size,
            speed: 0.0,
            begun: false,
            tries: 0,
            skipped: false,
            edit,
            mark: None,
        });
    }

    /// Einträge der Seite `from` auf die andere Seite übertragen, `into`: in diesen Unterordner
    /// der anderen Seite. Zu Laufwerken oder ohne offenen Ordner geht es nicht.
    pub fn transfer(&mut self, from: Side, items: &[FileEntry], into: Option<&str>) {
        if self.local.path.is_empty() {
            self.messages.push(t("Links ist kein Ordner offen, nur die Liste der Laufwerke.", "No folder is open on the left, only the list of drives.").into());
            return;
        }
        if !self.connected() {
            return;
        }
        let ldir = PathBuf::from(&self.local.path);
        let rdir = self.remote.path.clone();
        for e in items.iter().filter(|e| !e.is_drive) {
            match from {
                Side::Local => {
                    let to = into.map_or_else(|| rdir.clone(), |d| remote::remote_join(&rdir, d));
                    self.push(Direction::Upload, ldir.join(&e.name), remote::remote_join(&to, &e.name), e.is_dir, e.size, None);
                }
                Side::Remote => {
                    let to = into.map_or_else(|| ldir.clone(), |d| ldir.join(d));
                    self.push(Direction::Download, to.join(remote::local_name(&e.name)), remote::remote_join(&rdir, &e.name), e.is_dir, e.size, None);
                }
            }
        }
    }

    /// Dateien und Ordner aus dem Explorer in den offenen Ordner des Servers
    pub fn upload_paths(&mut self, paths: &[PathBuf], into: Option<&str>) {
        if !self.connected() {
            return;
        }
        let to = into.map_or_else(|| self.remote.path.clone(), |d| remote::remote_join(&self.remote.path, d));
        for p in paths {
            let (Some(name), Ok(m)) = (p.file_name(), std::fs::metadata(p)) else { continue };
            self.push(Direction::Upload, p.clone(), remote::remote_join(&to, &name.to_string_lossy()), m.is_dir(), m.len(), None);
        }
    }

    fn abort_running(&self) {
        match &self.xfer {
            Xfer::Ready(h) | Xfer::Connecting(h) => h.abort.set(),
            Xfer::Shared => {
                if let Some(h) = &self.main {
                    h.abort.set();
                }
            }
            Xfer::None => {}
        }
    }

    fn stop_running(&mut self) {
        if self.running.is_none() {
            return;
        }
        self.stop_wanted = true;
        self.abort_running();
    }

    pub fn set_paused(&mut self, on: bool) {
        self.paused = on;
        if on {
            self.stop_running();
        }
    }

    /// Aus der Warteschlange nehmen, ein laufender Auftrag wird abgebrochen
    pub fn drop_items(&mut self, ids: &[u64]) {
        if self.running.is_some_and(|r| ids.contains(&r)) {
            self.paused = false;
            self.stop_running();
        }
        let gone: Vec<u64> = self.queue.iter().filter(|i| ids.contains(&i.id) && i.state != ItemState::Running).filter_map(|i| i.edit.filter(|_| i.state == ItemState::Waiting)).collect();
        for e in &mut self.edits {
            if gone.contains(&e.id) {
                e.pending = None;
                e.sent = Some(false);
            }
        }
        self.queue.retain(|i| i.state == ItemState::Running || !ids.contains(&i.id));
    }

    pub fn clear_done(&mut self) {
        self.queue.retain(|i| matches!(i.state, ItemState::Waiting | ItemState::Running));
    }

    /// Gescheiterte noch einmal versuchen
    pub fn retry(&mut self, ids: &[u64]) {
        for i in self.queue.iter_mut().filter(|i| ids.contains(&i.id) && matches!(i.state, ItemState::Failed(_) | ItemState::Skipped)) {
            if i.state == ItemState::Skipped {
                i.begun = false;
            }
            i.state = ItemState::Waiting;
            i.tries = 0;
        }
    }

    pub fn answer_exists(&mut self, act: Act, all: bool) {
        if !matches!(self.question, Some(Question::Exists { .. })) {
            return;
        }
        if let Some(Question::Exists { reply, .. }) = self.question.take() {
            let _ = reply.send((act, all));
        }
        self.asked = None;
        if all {
            self.exists_all = Some(act);
        }
    }

    // ---- Ordner ----------------------------------------------------------------

    /// Startordner auf diesem PC: Einstellung, sonst der zuletzt benutzte, sonst "Downloads"
    pub fn open_local_start(&mut self, last: Option<&str>) {
        let own = expand_env(self.settings.local_dir.trim());
        let home = || std::env::var_os("USERPROFILE").map(PathBuf::from).map(|p| p.join("Downloads"));
        let dir = [Some(PathBuf::from(own)), last.map(PathBuf::from), home()].into_iter().flatten().find(|p| p.is_absolute());
        self.go(Side::Local, &dir.map(|d| d.display().to_string()).unwrap_or_default());
    }

    pub fn pane(&self, side: Side) -> &PaneState {
        match side {
            Side::Local => &self.local,
            Side::Remote => &self.remote,
        }
    }

    pub fn pane_mut(&mut self, side: Side) -> &mut PaneState {
        match side {
            Side::Local => &mut self.local,
            Side::Remote => &mut self.remote,
        }
    }

    pub fn send(&mut self, cmd: Cmd) {
        if self.connected() {
            if let Some(h) = &self.main {
                self.remote.loading = true;
                let _ = h.tx.send(cmd);
            }
        }
    }

    /// Ordner öffnen. Links ist der leere Pfad die Liste der Laufwerke.
    pub fn go(&mut self, side: Side, path: &str) {
        match side {
            Side::Remote => {
                let p = path.trim();
                if !p.is_empty() {
                    self.send(Cmd::Cd(p.to_string()));
                }
            }
            Side::Local => {
                self.local_serial += 1;
                self.local.loading = true;
                let (n, tx, ctx) = (self.local_serial, self.local_tx.clone(), self.ctx.clone());
                let mut path = path.trim().trim_matches('"').replace('/', "\\");
                // "C:" ist für Windows der zuletzt benutzte Ordner des Laufwerks
                if path.len() == 2 && path.ends_with(':') {
                    path.push('\\');
                }
                std::thread::spawn(move || {
                    let r = if path.is_empty() {
                        Ok(transfer_core::files::drives())
                    } else if !Path::new(&path).is_absolute() {
                        Err(tf("{} ist kein vollständiger Pfad.", "{} is not a full path.", &[&path]))
                    } else {
                        transfer_core::files::list_local(Path::new(&path), true).map_err(|e| format!("{path}: {e}"))
                    };
                    let _ = tx.send((n, path, r));
                    ctx.request_repaint();
                });
            }
        }
    }

    /// Ordner darüber, `None` ganz oben. Links heißt "" die Liste der Laufwerke.
    pub fn parent_dir(&self, side: Side) -> Option<String> {
        let path = &self.pane(side).path;
        match side {
            _ if path.is_empty() => None,
            Side::Remote => (path != "/").then(|| remote::remote_parent(path)),
            Side::Local => Some(Path::new(path).parent().map(|p| p.display().to_string()).unwrap_or_default()),
        }
    }

    pub fn up(&mut self, side: Side) {
        match side {
            Side::Remote => self.send(Cmd::CdUp),
            Side::Local => {
                let parent = self.parent_dir(side).unwrap_or_default();
                self.go(Side::Local, &parent);
            }
        }
    }

    pub fn enter(&mut self, side: Side, name: &str) {
        match side {
            Side::Remote => self.send(Cmd::Cd(remote::remote_join(&self.remote.path, name))),
            Side::Local => {
                let p = Path::new(&self.local.path).join(name).display().to_string();
                self.go(Side::Local, &p);
            }
        }
    }

    pub fn refresh(&mut self, side: Side) {
        match side {
            Side::Remote => self.send(Cmd::Refresh),
            Side::Local => {
                let p = self.local.path.clone();
                self.go(Side::Local, &p);
            }
        }
    }

    /// Auch aus der Ansicht: getrennt läuft kein `poll`, links geht es trotzdem weiter
    pub fn poll_local(&mut self) {
        let lists: Vec<LocalList> = self.local_rx.as_ref().map(|r| r.try_iter().collect()).unwrap_or_default();
        for (n, path, r) in lists {
            if n != self.local_serial {
                continue;
            }
            match r {
                Ok(v) => self.local.fill(path, v),
                Err(e) => {
                    self.local.loading = false;
                    self.local.address = self.local.path.clone();
                    // Beim Start gibt es noch keinen Ordner: dann die Laufwerke
                    if self.local.path.is_empty() && self.local.entries.is_empty() {
                        self.go(Side::Local, "");
                    } else {
                        self.local.error = Some(e);
                    }
                }
            }
        }
        let mut done = false;
        let mut failed = Vec::new();
        self.ops.retain(|rx| match rx.try_recv() {
            Ok(r) => {
                done = true;
                failed.extend(r.err());
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => false,
        });
        self.messages.extend(failed);
        if done {
            self.refresh(Side::Local);
        }
        let mut loaded = Vec::new();
        self.loading.retain(|(_, rx)| match rx.try_recv() {
            Ok(x) => {
                loaded.push(x);
                false
            }
            Err(e) => e == mpsc::TryRecvError::Empty,
        });
        for (path, r) in loaded {
            match r {
                Ok((bytes, stamp)) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.open_editor(Target::Local { path, stamp }, name, &bytes, text::Eol::Crlf);
                }
                Err(e) => self.messages.push(e),
            }
        }
    }

    /// Dateiaktion auf diesem PC im Hintergrund, danach neu laden
    fn local_op(&mut self, f: impl FnOnce() -> Result<(), String> + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
        self.ops.push(rx);
    }

    // ---- Dateiaktionen ---------------------------------------------------------

    pub fn make_dir(&mut self, side: Side, name: &str) {
        self.pane_mut(side).want = Some(name.to_string());
        match side {
            Side::Remote => self.send(Cmd::Mkdir(name.to_string())),
            Side::Local => {
                let p = Path::new(&self.local.path).join(name);
                self.local_op(move || std::fs::create_dir(&p).map_err(|e| format!("{}: {e}", p.display())));
            }
        }
    }

    pub fn rename(&mut self, side: Side, from: &str, to: &str) {
        self.pane_mut(side).want = Some(to.to_string());
        match side {
            Side::Remote => self.send(Cmd::Rename(from.to_string(), to.to_string())),
            Side::Local => {
                let (a, b) = (Path::new(&self.local.path).join(from), Path::new(&self.local.path).join(to));
                self.local_op(move || {
                    // `rename` ersetzt unter Windows eine vorhandene Datei ohne Rückfrage. Nur andere
                    // Groß- und Kleinschreibung ist dieselbe Datei
                    if b.exists() && a.to_string_lossy().to_lowercase() != b.to_string_lossy().to_lowercase() {
                        return Err(tf("{} gibt es schon.", "{} already exists.", &[&b.display().to_string()]));
                    }
                    std::fs::rename(&a, &b).map_err(|e| format!("{}: {e}", a.display()))
                });
            }
        }
    }

    /// Einträge in einen Ordner derselben Seite verschieben
    pub fn move_into(&mut self, side: Side, names: Vec<String>, folder: &str) {
        match side {
            Side::Remote => self.send(Cmd::Move(names, folder.to_string())),
            Side::Local => {
                let dir = PathBuf::from(&self.local.path);
                let to = dir.join(folder);
                self.local_op(move || {
                    for n in names {
                        let target = to.join(&n);
                        if target.exists() {
                            return Err(tf("{} gibt es schon.", "{} already exists.", &[&target.display().to_string()]));
                        }
                        std::fs::rename(dir.join(&n), &target).map_err(|e| format!("{n}: {e}"))?;
                    }
                    Ok(())
                });
            }
        }
    }

    /// Hat der Ordner links einen Papierkorb? Freigaben und Wechseldatenträger nicht.
    pub fn recycles(&self) -> bool {
        use transfer_core::sshkeys::files::KeyFs;
        WinFs.has_recycle_bin(Path::new(&self.local.path))
    }

    pub fn delete(&mut self, side: Side, items: Vec<FileEntry>) {
        match side {
            Side::Remote => self.send(Cmd::Delete(items)),
            Side::Local => {
                let dir = PathBuf::from(&self.local.path);
                let paths: Vec<PathBuf> = items.iter().filter(|e| !e.is_drive).map(|e| dir.join(&e.name)).collect();
                self.local_op(move || {
                    use transfer_core::sshkeys::files::KeyFs;
                    WinFs.recycle(&paths).map_err(|left| {
                        let names: Vec<String> = left.iter().map(|p| p.display().to_string()).collect();
                        tf("Nicht gelöscht: {}", "Not deleted: {}", &[&names.join(", ")])
                    })
                });
            }
        }
    }

    /// Eine Shell gibt es nur dort, wo die Dateien über SSH kommen
    pub fn has_shell(&self) -> bool {
        self.settings.proto == TransferProto::Sftp && self.connected()
    }

    /// Verbindung, aus der diese Dateien kommen (auch bei "Dateien öffnen")
    pub fn conn_id(&self) -> &str {
        self.spec.conn_id.strip_prefix(FILES_ID).unwrap_or(&self.spec.conn_id)
    }

    /// Terminal im offenen Ordner des Servers, mit derselben Anmeldung. `look`: Aussehen und
    /// Mitschrift aus den Einstellungen der Verbindung.
    pub fn shell_spec(&self, look: PuttySettings) -> Option<LaunchSpec> {
        if !self.has_shell() {
            return None;
        }
        let mut s = self.spec.clone();
        s.conn_id = format!("{SHELL_ID}{}", self.conn_id());
        s.protocol = Protocol::Putty;
        s.settings = ProtoSettings::Putty(PuttySettings { proto: PuttyProto::Ssh, port: self.port, compression: self.settings.compression, builtin: Some(true), ..look });
        s.host = self.host.clone();
        s.start_dir = self.remote.path.clone();
        if self.typed {
            (s.username, s.password) = (self.user.clone(), self.password.to_string());
            s.cred_extra = Default::default();
        } else if s.username.trim().is_empty() {
            s.username = self.user.clone();
        }
        Some(s)
    }

    /// Benutzer und Gruppen des Servers mit Nummer, nur SFTP. Die Antwort kommt nach, wenn die Verbindung
    /// gerade beschäftigt ist.
    pub fn accounts(&self) -> Option<mpsc::Receiver<transfer_core::sftp::Accounts>> {
        if !self.connected() || self.settings.proto != TransferProto::Sftp {
            return None;
        }
        let (done, rx) = mpsc::channel();
        self.main.as_ref()?.tx.send(Cmd::Accounts { done }).ok()?;
        Some(rx)
    }

    // ---- Bearbeiten ------------------------------------------------------------

    /// Öffnet "Bearbeiten" diese Datei im eingebauten Editor?
    pub fn is_text(e: &FileEntry) -> bool {
        !e.is_dir && !e.is_drive && e.size <= text::MAX_BYTES && opener(&e.name) != Opener::Refused && !known_binary(&e.name)
    }

    /// "Bearbeiten": Text im eingebauten Editor, alles andere im Programm, das Windows dafür nimmt
    pub fn edit(&mut self, side: Side, e: &FileEntry) {
        self.start_edit(side, e, Self::is_text(e));
    }

    /// "Mit Windows-Programm öffnen"
    pub fn edit_outside(&mut self, side: Side, e: &FileEntry) {
        self.start_edit(side, e, false);
    }

    fn start_edit(&mut self, side: Side, e: &FileEntry, inside: bool) {
        if e.is_dir || e.is_drive {
            return;
        }
        if opener(&e.name) == Opener::Refused {
            self.messages.push(tf("{} ist ein Programm und lässt sich hier nicht öffnen, nur übertragen.", "{} is a program and cannot be opened here, only transferred.", &[&e.name]));
            return;
        }
        if side == Side::Remote {
            self.edit_remote(e, inside);
            return;
        }
        let path = Path::new(&self.local.path).join(&e.name);
        if !inside {
            self.launch(&path);
            return;
        }
        if let Some(ed) = self.editors.iter_mut().find(|x| matches!(&x.target, Target::Local { path: p, .. } if *p == path)) {
            ed.bring_up();
            return;
        }
        if self.loading.iter().any(|(p, _)| *p == path) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (ctx, p) = (self.ctx.clone(), path.clone());
        std::thread::spawn(move || {
            let stamp = stamp_of(&p);
            let r = std::fs::read(&p).map(|b| (b, stamp)).map_err(|e| format!("{}: {e}", p.display()));
            let _ = tx.send((p, r));
            ctx.request_repaint();
        });
        self.loading.push((path, rx));
    }

    /// Datei vom Server holen, öffnen und nach dem Speichern wieder hochladen
    fn edit_remote(&mut self, e: &FileEntry, inside: bool) {
        let name = remote::local_name(&e.name);
        let remote_path = remote::remote_join(&self.remote.path, &e.name);
        // Schon offen: nicht noch einmal holen, sonst wären Änderungen weg
        if let Some(x) = self.edits.iter_mut().find(|x| x.remote == remote_path) {
            let id = x.id;
            if let Some(ed) = self.editors.iter_mut().find(|ed| ed.edit() == Some(id)) {
                ed.bring_up();
            } else if x.stamp.is_some() {
                x.inside = inside;
                self.show_edit(id);
            }
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let work = self.work.get_or_insert_with(|| crate::winutil::temp_dir().join(format!("transfer-{}-{}", std::process::id(), self.serial))).clone();
        let dir = work.join(id.to_string());
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.messages.push(format!("{}: {err}", dir.display()));
            return;
        }
        let local = dir.join(&name);
        self.edits.push(Edit { id, local: local.clone(), remote: remote_path.clone(), stamp: None, pending: None, auto: false, looked: Instant::now(), inside, outbox: None, sent: None });
        self.push(Direction::Download, local, remote_path, false, e.size, Some(id));
    }

    fn open_edit(&mut self, id: u64) {
        let Some(x) = self.edits.iter_mut().find(|x| x.id == id) else { return };
        x.stamp = stamp_of(&x.local);
        self.show_edit(id);
    }

    /// Geholte Datei zeigen, im Editor oder im Programm von Windows
    fn show_edit(&mut self, id: u64) {
        let Some(x) = self.edits.iter().find(|x| x.id == id) else { return };
        if !x.inside {
            self.launch_edit(id);
            return;
        }
        let (local, path) = (x.local.clone(), x.remote.clone());
        let name = path.rsplit('/').next().unwrap_or_default().to_string();
        let opened = match std::fs::read(&local) {
            Ok(bytes) => self.open_editor(Target::Remote { path, edit: id }, name, &bytes, text::Eol::Lf),
            Err(e) => {
                self.messages.push(format!("{name}: {e}"));
                false
            }
        };
        if !opened {
            self.forget_edit(id);
        }
    }

    fn open_editor(&mut self, target: Target, name: String, bytes: &[u8], eol: text::Eol) -> bool {
        let doc = (bytes.len() as u64 <= text::MAX_BYTES).then(|| text::decode(bytes, eol)).flatten();
        let Some(doc) = doc else {
            self.messages.push(tf("{} ist keine Textdatei. Rechtsklick > \"Mit Windows-Programm öffnen\" nimmt das passende Programm.", "{} is not a text file. Right-click > \"Open with Windows program\" uses the matching program.", &[&name]));
            return false;
        };
        let id = self.next_id;
        self.next_id += 1;
        self.editors.push(Editor::new(id, target, name, doc, self.editors.len()));
        true
    }

    /// Text des Editors sichern: auf diesem PC in die Datei, sonst hochladen. `false`: nicht gespeichert,
    /// der Grund steht im Editor.
    pub fn save_editor(&mut self, ed: &mut Editor) -> bool {
        let r = self.store_editor(ed);
        match r {
            Ok(()) => ed.mark_saved(),
            Err(e) => ed.note = Some((true, e)),
        }
        ed.note.is_none()
    }

    fn store_editor(&mut self, ed: &mut Editor) -> Result<(), String> {
        let bytes = text::encode(&ed.text, ed.enc, ed.eol).map_err(|c| tf("Das Zeichen {} gibt es in {} nicht. Unten eine andere Kodierung wählen.", "{} does not exist in {}. Choose another encoding below.", &[&c.to_string(), ed.enc.name()]))?;
        match &mut ed.target {
            Target::Local { path, stamp } => {
                let now = stamp_of(path);
                if now.is_some() && now != *stamp {
                    // Der nächste Versuch weiß davon
                    *stamp = now;
                    return Err(t("Die Datei wurde inzwischen anderswo geändert. Noch einmal speichern überschreibt sie.", "The file was changed elsewhere in the meantime. Saving again overwrites it.").into());
                }
                std::fs::write(&*path, bytes).map_err(|e| e.to_string())?;
                *stamp = stamp_of(path);
                if path.parent().is_some_and(|p| p == Path::new(&self.local.path)) {
                    self.refresh(Side::Local);
                }
                Ok(())
            }
            Target::Remote { edit, .. } => {
                let id = *edit;
                let Some(x) = self.edits.iter_mut().find(|x| x.id == id) else {
                    return Err(t("Die Verbindung wurde geschlossen.", "The connection was closed.").into());
                };
                x.outbox = Some(bytes);
                self.send_edit(id)
            }
        }
    }

    /// Gespeicherten Stand hochladen. Läuft der vorige noch, folgt dieser danach: die Datei wird gerade
    /// gelesen.
    fn send_edit(&mut self, id: u64) -> Result<(), String> {
        let ours = |i: &Item| i.edit == Some(id) && i.dir == Direction::Upload;
        if self.queue.iter().any(|i| ours(i) && i.state == ItemState::Running) {
            return Ok(());
        }
        let Some(x) = self.edits.iter_mut().find(|x| x.id == id) else { return Ok(()) };
        let Some(bytes) = &x.outbox else { return Ok(()) };
        std::fs::write(&x.local, bytes).map_err(|e| format!("{}: {e}", x.local.display()))?;
        (x.outbox, x.pending, x.sent) = (None, stamp_of(&x.local), None);
        // Ältere Aufträge derselben Datei sind damit überholt
        self.queue.retain(|i| !(ours(i) && matches!(i.state, ItemState::Waiting | ItemState::Failed(_))));
        self.upload_edit(id);
        Ok(())
    }

    /// Wo das Hochladen einer Datei im Editor steht, `true`: es ging schief
    pub fn sending(&self, id: u64) -> Option<(bool, String)> {
        let x = self.edits.iter().find(|x| x.id == id)?;
        let s = if x.pending.is_some() || x.outbox.is_some() {
            if !self.connected() {
                (true, t("Nicht verbunden, wird danach hochgeladen", "Not connected, uploads afterwards"))
            } else if self.paused {
                (true, t("Die Warteschlange ist angehalten", "The queue is paused"))
            } else {
                (false, t("Wird hochgeladen ...", "Uploading ..."))
            }
        } else {
            match x.sent? {
                true => (false, t("Gespeichert und hochgeladen", "Saved and uploaded")),
                false => (true, t("Nicht hochgeladen, Speichern versucht es noch einmal", "Not uploaded, saving tries again")),
            }
        };
        Some((s.0, s.1.to_string()))
    }

    pub fn editor_closed(&mut self, ed: &Editor) {
        if self.editor_active == Some(ed.id) {
            self.editor_active = None;
        }
        if let Some(id) = ed.edit() {
            self.forget_edit(id);
        }
    }

    /// Zwischendatei des Editors aufräumen, sobald er zu und alles hochgeladen ist. Was noch nicht oben
    /// ist, bleibt: erneutes Bearbeiten öffnet genau diesen Stand.
    fn forget_edit(&mut self, id: u64) {
        let open = self.editors.iter().any(|e| e.edit() == Some(id));
        let Some(i) = self.edits.iter().position(|x| x.id == id && x.inside) else { return };
        let x = &self.edits[i];
        if open || x.pending.is_some() || x.outbox.is_some() || stamp_of(&x.local) != x.stamp {
            return;
        }
        if let Some(d) = x.local.parent() {
            let _ = std::fs::remove_dir_all(d);
        }
        self.edits.remove(i);
    }

    fn launch_edit(&mut self, id: u64) {
        let Some(x) = self.edits.iter().find(|x| x.id == id) else { return };
        let path = x.local.clone();
        self.launch(&path);
    }

    /// Mit dem Programm öffnen, das Windows dafür nimmt; was Windows ausführen würde, nur in Notepad
    fn launch(&mut self, file: &Path) {
        #[cfg(not(test))]
        {
            let path = file.display().to_string();
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let notepad = || crate::winutil::shell_execute(&crate::winutil::system_file("notepad.exe").display().to_string(), &format!("\"{path}\""), "", false, true);
            let r = match opener(&name) {
                Opener::System => crate::winutil::shell_execute(&path, "", "", false, true).or_else(|_| notepad()),
                _ => notepad(),
            };
            if let Err(e) = r {
                self.messages.push(format!("{path}: {e}"));
            }
        }
        #[cfg(test)]
        let _ = file;
    }

    /// Wurde eine geöffnete Datei gespeichert? Erst fragen, wenn sie sich eine Sekunde nicht mehr
    /// ändert, sonst ginge eine halb geschriebene hoch.
    fn check_edits(&mut self) {
        let mut found = None;
        let mut auto = Vec::new();
        for x in &mut self.edits {
            if x.inside || x.pending.is_some() || x.stamp.is_none() || x.looked.elapsed() < Duration::from_secs(1) {
                continue;
            }
            x.looked = Instant::now();
            let Some(now) = stamp_of(&x.local).filter(|n| Some(*n) != x.stamp) else { continue };
            if now.0.elapsed().is_ok_and(|a| a < Duration::from_secs(1)) {
                continue;
            }
            if x.auto {
                x.pending = Some(now);
                auto.push(x.id);
            } else if self.question.is_none() && found.is_none() {
                x.pending = Some(now);
                found = Some((x.id, remote::remote_join("", x.remote.rsplit('/').next().unwrap_or_default()).trim_start_matches('/').to_string()));
            }
        }
        if !self.edits.is_empty() {
            self.ctx.request_repaint_after(Duration::from_secs(1));
        }
        for id in auto {
            self.upload_edit(id);
        }
        if let Some((edit, name)) = found {
            self.ask(Question::Upload { edit, name });
        }
    }

    fn upload_edit(&mut self, id: u64) {
        let Some(x) = self.edits.iter().find(|x| x.id == id) else { return };
        let (l, r, size) = (x.local.clone(), x.remote.clone(), x.pending.map_or(0, |p| p.1));
        self.push(Direction::Upload, l, r, false, size, Some(id));
    }

    /// Antwort auf "Datei wurde gespeichert, hochladen?"
    pub fn answer_upload(&mut self, yes: bool, always: bool) {
        let Some(Question::Upload { edit, .. }) = &self.question else { return };
        let id = *edit;
        self.question = None;
        self.asked = None;
        if let Some(x) = self.edits.iter_mut().find(|x| x.id == id) {
            x.auto |= always;
            if !yes {
                // Dieser Stand ist beantwortet, der nächste fragt wieder
                x.stamp = x.pending.take();
                return;
            }
        }
        self.upload_edit(id);
    }

    // ---- Ziehen in den Explorer ------------------------------------------------

    /// Was das Ziehen aus dem Fenster an Windows übergibt. `Err`: Grund, warum es gerade nicht geht.
    fn drag_source(&mut self, side: Side) -> Result<Option<drag::Source>, String> {
        let items: Vec<FileEntry> = self.pane(side).chosen().into_iter().filter(|e| !e.is_drive).collect();
        if items.is_empty() {
            return Ok(None);
        }
        if side == Side::Local {
            let dir = PathBuf::from(&self.local.path);
            return Ok(Some(drag::Source::Ready(items.iter().map(|e| dir.join(&e.name)).collect())));
        }
        let Some(tx) = self.main.as_ref().filter(|_| self.connected()).map(|h| h.tx.clone()) else { return Ok(None) };
        if self.remote.loading || (matches!(self.xfer, Xfer::Shared) && self.running.is_some()) {
            return Err(t("Die Verbindung ist gerade beschäftigt. Bitte warten, bis sie fertig ist.", "The connection is busy. Please wait until it is finished.").into());
        }
        let (cwd, dest) = (self.remote.path.clone(), drag::own_dir().join(format!("{}-{}", self.serial, self.next_id)));
        self.next_id += 1;
        let items: Vec<(String, bool)> = items.iter().map(|e| (e.name.clone(), e.is_dir)).collect();
        Ok(Some(drag::Source::Later(Box::new(move || {
            let (done, rx) = mpsc::channel();
            tx.send(Cmd::Fetch { cwd, items, dest, limit: drag::LIMIT, done }).map_err(|e| e.to_string())?;
            rx.recv_timeout(Duration::from_secs(60)).map_err(|_| t("Der Server braucht zu lange. Bitte über den Ordner links übertragen.", "The server takes too long. Please transfer via the folder on the left.").to_string())?
        }))))
    }

    /// Bildschirmfoto (`REMOTEJECT_DIALOG=transfer`): fertige Sitzung mit Beispieldaten, ohne Netz
    /// Foto: Beispieldatei vom Server im Editor, `find` mit Suchleiste
    pub fn demo_editor(&mut self, find: bool) {
        let text = "server {\n    listen 443 ssl;\n    server_name www.example.com;\n    root /var/www/html;\n\n    ssl_certificate     /etc/ssl/www.pem;\n    ssl_certificate_key /etc/ssl/www.key;\n\n    location / {\n        try_files $uri $uri/ =404;\n    }\n}\n";
        let target = Target::Remote { path: "/etc/nginx/sites-available/www.conf".into(), edit: 0 };
        if self.open_editor(target, "www.conf".into(), text.as_bytes(), text::Eol::Lf) && find {
            self.editors[0].demo_find("ssl");
        }
    }

    pub fn demo(spec: &LaunchSpec, ctx: &egui::Context) -> Option<TransferTab> {
        let mut tab = TransferTab::pending(spec, ctx)?;
        tab.question = None;
        tab.prepared = true;
        tab.phase = Phase::Connected;
        let day = |d: u32, h: u32| chrono::NaiveDate::from_ymd_opt(2026, 12, d).and_then(|x| x.and_hms_opt(h, 14, 0));
        use crate::i18n::sample;
        let dir = |name: &str, d| FileEntry { name: name.into(), is_dir: true, modified: day(d, 9), attrib: "drwxr-xr-x".into(), owner: "www-data".into(), group: "www-data".into(), ..Default::default() };
        let file = |name: &str, size, d| FileEntry { name: name.into(), size, modified: day(d, 15), attrib: "-rw-r--r--".into(), owner: "www-data".into(), group: "www-data".into(), ..Default::default() };
        tab.local.fill(sample(r"C:\Projekte\Webseite", r"C:\Projects\Website").into(), vec![dir(sample("bilder", "images"), 3), dir(sample("vorlagen", "templates"), 18), file("index.html", 18_240, 21), file(sample("stil.css", "style.css"), 9_911, 20), file(sample("handbuch.pdf", "manual.pdf"), 4_812_330, 12), file(sample("sicherung.zip", "backup.zip"), 268_435_456, 1)]);
        tab.remote.fill("/var/www/html".into(), vec![dir(sample("bilder", "images"), 2), dir("css", 5), dir(sample("protokolle", "logs"), 21), file("index.html", 17_902, 14), file(".htaccess", 612, 4), file("robots.txt", 88, 4), file(sample("wartung.html", "maintenance.html"), 1_204, 9)]);
        tab.local.selected = BTreeSet::from(["index.html".into(), sample("stil.css", "style.css").into()]);
        tab.push(Direction::Upload, sample(r"C:\Projekte\Webseite\handbuch.pdf", r"C:\Projects\Website\manual.pdf").into(), sample("/var/www/html/handbuch.pdf", "/var/www/html/manual.pdf").into(), false, 4_812_330, None);
        tab.push(Direction::Upload, sample(r"C:\Projekte\Webseite\sicherung.zip", r"C:\Projects\Website\backup.zip").into(), sample("/var/www/html/sicherung.zip", "/var/www/html/backup.zip").into(), false, 268_435_456, None);
        tab.push(Direction::Download, sample(r"C:\Projekte\Webseite\protokolle", r"C:\Projects\Website\logs").into(), sample("/var/www/html/protokolle", "/var/www/html/logs").into(), true, 0, None);
        tab.queue[0].state = ItemState::Done;
        let i = &mut tab.queue[1];
        (i.state, i.done, i.total, i.speed, i.file) = (ItemState::Running, 101_000_000, 268_435_456, 11_400_000.0, sample("sicherung.zip", "backup.zip").into());
        tab.running = Some(i.id);
        tab.note(LogKind::Info, "SFTP".into());
        Some(tab)
    }
}

impl Drop for TransferTab {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_takes_port_from_target() {
        assert_eq!(endpoint("srv1", 22), ("srv1".into(), 22));
        assert_eq!(endpoint(" srv1:2222 ", 22), ("srv1".into(), 2222));
        assert_eq!(endpoint("sftp://admin@srv1:2222/var/www", 22), ("srv1".into(), 2222));
        assert_eq!(endpoint("[fe80::1]:990", 21), ("fe80::1".into(), 990));
    }

    /// Was Windows ausführen würde, öffnet nur Notepad oder gar nicht
    #[test]
    fn server_files_never_run() {
        for n in ["setup.exe", "x.LNK", "a.msi", "liste.xll", "b.scr", "evil.exe. "] {
            assert_eq!(opener(n), Opener::Refused, "{n}");
        }
        for n in ["start.bat", "x.PS1", "a.js", "app.hta", "Dockerfile", ".bashrc", "nginx.conf", "x.reg", "a.vbs."] {
            assert_eq!(opener(n), Opener::Notepad, "{n}");
        }
        for n in ["a.jnlp", "a.wsc", "a.iqy", "a.psc1", "a.mde", "a.themepack", "x.searchConnector-ms"] {
            assert_eq!(opener(n), Opener::Refused, "{n}");
        }
        assert_eq!(opener("bild.png"), Opener::System);
        assert_eq!(opener("liste.xlsx"), Opener::System);
    }

    #[test]
    fn leaving_a_folder_selects_it() {
        assert_eq!(child_towards("/var", "/var/www/html"), Some("www".into()));
        assert_eq!(child_towards("/", "/var"), Some("var".into()));
        assert_eq!(child_towards(r"C:\", r"C:\Daten\x"), Some("Daten".into()));
        assert_eq!(child_towards("/var", "/etc"), None);
        assert_eq!(child_towards("/va", "/var"), None);
    }

    #[test]
    fn environment_in_the_start_folder() {
        std::env::set_var("REMOTEJECT_TEST_DIR", r"D:\Daten");
        assert_eq!(expand_env(r"%REMOTEJECT_TEST_DIR%\x"), r"D:\Daten\x");
        assert_eq!(expand_env("100% %GIBT_ES_NICHT%"), "100% %GIBT_ES_NICHT%");
    }

    #[test]
    fn folders_come_first_and_sort_keeps_them() {
        let e = |n: &str, d: bool, s: u64| FileEntry { name: n.into(), is_dir: d, size: s, ..Default::default() };
        let mut p = PaneState { entries: Arc::new(vec![e("b10.txt", false, 1), e("B2.txt", false, 9), e("z", true, 0), e("a", true, 0)]), ..Default::default() };
        let names = |p: &PaneState| p.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        p.sort_entries();
        assert_eq!(names(&p), ["a", "z", "B2.txt", "b10.txt"]);
        p.sort = (1, false);
        p.sort_entries();
        assert_eq!(names(&p)[2..], ["B2.txt", "b10.txt"]);
        assert!(p.entries[0].is_dir && p.entries[1].is_dir);
    }
}
