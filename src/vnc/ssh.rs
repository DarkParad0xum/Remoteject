//! Weg zum VNC-Server durch einen SSH-Tunnel: `ssh.exe -W ziel:port`, dessen Standardein- und
//! -ausgabe der Bytestrom der Brücke ist. Kein offener Port, keine Shell, keine Kennwörter in
//! Befehlszeile, Datei oder Umgebung. Fragen von ssh kommen über `askpass.rs` hier an: das
//! hinterlegte Kennwort beantwortet genau eine, alles andere der Benutzer ([`Desk`],
//! `dialogs::vnc`), den Schlüssel eines neuen Servers immer er.
//!
//! Es gelten die known_hosts und die ssh-Konfiguration des Benutzers (Aliasnamen, Sprungserver).
//! Was daran die Prüfung des Servers aufheben oder Nebenwirkungen haben kann, setzt [`COMMON_OPTIONS`]
//! fest: bei ssh gewinnt der erste Wert, und die Befehlszeile kommt vor den Dateien.

use super::askpass::{self, Request};
use super::bridge::{End, Link, Route, Stop};
use crate::i18n::{t, tf};
use crate::model::VncSettings;
use std::collections::HashSet;
use std::io::Read;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::{OpenProcess, OpenThread, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE, THREAD_SUSPEND_RESUME};
use zeroize::Zeroizing;

/// Gilt für den Tunnel und die Shell im Terminal (`term::login`): eine Härtung kommt so in beide.
/// `ServerAliveInterval` fehlt: der Tunnel nimmt 15, die Shell den Wert aus den Einstellungen.
pub(crate) const COMMON_OPTIONS: &[&str] = &[
    // Wer der Server ist, entscheidet der Benutzer, und gemerkt wird es an der üblichen Stelle
    "StrictHostKeyChecking=ask",
    "UserKnownHostsFile=~/.ssh/known_hosts ~/.ssh/known_hosts2",
    "NoHostAuthenticationForLocalhost=no",
    "VerifyHostKeyDNS=no",
    "KnownHostsCommand=none",
    "UpdateHostKeys=no",
    // Fragen müssen gestellt werden können
    "BatchMode=no",
    "NumberOfPasswordPrompts=3",
    // Nur der eine Bytestrom: nichts weiterreichen, nichts ausführen, nichts teilen
    "ClearAllForwardings=yes",
    "ForwardAgent=no",
    "GSSAPIDelegateCredentials=no",
    "ForwardX11=no",
    "Tunnel=no",
    "PermitLocalCommand=no",
    "RemoteCommand=none",
    "AddKeysToAgent=no",
    "ControlMaster=no",
    "ControlPath=none",
    "StdinNull=no",
    "ForkAfterAuthentication=no",
    // Auf Stufe INFO steht, warum eine Weiterleitung scheitert
    "LogLevel=INFO",
    "ConnectTimeout=15",
    "ServerAliveCountMax=3",
];

/// Ab da kennt ssh alle [`COMMON_OPTIONS`] (`StdinNull`, `ForkAfterAuthentication`), fragt immer über
/// `SSH_ASKPASS` (8.4) und stellt Fragen des Servers "(benutzer@host)" voran (siehe `kind`).
const MIN_VERSION: (u16, u16) = (8, 7);
/// So viel Fehlerausgabe von ssh wird behalten.
const MAX_STDERR: usize = 16 * 1024;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- Fragen an den Benutzer ------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AskKind {
    /// Der Schlüssel des SSH-Servers ist unbekannt
    HostKey,
    /// Andere Frage, auf die nur Ja oder Abbrechen passt
    Confirm,
    /// Kennwort, Passphrase, Einmalcode
    Secret,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub kind: AskKind,
    /// Text von ssh. Er kann vom Server stammen, Steuerzeichen sind entfernt
    pub text: String,
    /// Dieselbe Frage kam schon: die Antwort darauf war falsch
    pub again: bool,
}

pub type Reply = mpsc::Sender<Zeroizing<String>>;

/// Übergabe einer Frage vom Thread der Pipe an die Oberfläche. Wer die Antwortseite fallen lässt,
/// lehnt ab.
#[derive(Clone, Default)]
pub struct Desk(Arc<Mutex<Option<(Ask, Reply)>>>);

impl Desk {
    pub fn take(&self) -> Option<(Ask, Reply)> {
        lock(&self.0).take()
    }

    pub(crate) fn put(&self, ask: Ask) -> mpsc::Receiver<Zeroizing<String>> {
        let (tx, rx) = mpsc::channel();
        *lock(&self.0) = Some((ask, tx));
        rx
    }

    fn ask(&self, ask: Ask, wake: fn(), quit: &dyn Fn() -> bool) -> Option<Zeroizing<String>> {
        let rx = self.put(ask);
        wake();
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(a) => return Some(a),
                Err(mpsc::RecvTimeoutError::Timeout) if !quit() => {}
                Err(_) => {
                    self.take();
                    return None;
                }
            }
        }
    }
}

/// Text von ssh oder vom Server für die Anzeige: ohne Steuerzeichen und ohne Zeichen, die die
/// Schreibrichtung umdrehen, begrenzt.
pub(crate) fn clean(text: &str) -> String {
    let bidi = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars().filter(|c| *c == '\n' || !(c.is_control() || bidi(*c))).take(MAX_STDERR).collect::<String>().trim().to_string()
}

/// Text des VNC-Servers oder der Seite für eine Meldung: eine Zeile, höchstens 300 Zeichen.
pub fn brief(text: &str) -> String {
    clean(text).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect()
}

/// Fragen des Servers beginnen bei ssh immer mit "(benutzer@host) ", die Frage nach dem Hostschlüssel
/// lässt sich so nicht nachmachen.
pub(crate) fn kind(r: &Request) -> AskKind {
    if r.prompt.starts_with("The authenticity of host ") && r.prompt.contains("(yes/no") {
        AskKind::HostKey
    } else if r.hint == "confirm" || !r.prompt.starts_with('(') && r.prompt.contains("(yes/no") {
        AskKind::Confirm
    } else {
        AskKind::Secret
    }
}

// ---- Ziel und Befehlszeile -------------------------------------------------------------

#[derive(Clone)]
pub struct Tunnel {
    host: String,
    port: u16,
    user: String,
    key_file: String,
    password: Zeroizing<String>,
    /// Vom SSH-Server aus gesehen
    target: (String, u16),
}

fn invalid(what: &str, value: &str) -> String {
    tf("SSH-Tunnel: {} \"{}\" ist nicht erlaubt.", "SSH tunnel: {} \"{}\" is not allowed.", &[what, &clean(value)])
}

/// Nur Zeichen aus Namen und Adressen: kein Leerzeichen, kein `@`, kein `/` (ssh kennt auch
/// `benutzer@host` und `ssh://`), nicht mit `-` am Anfang (wäre eine Option).
pub(crate) fn host_ok(h: &str) -> bool {
    !h.is_empty() && !h.starts_with('-') && h.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
}

/// Auch Domänenbenutzer (`DOM\name`, `name@domäne`). Sonst nichts, was eine Shell oder ssh deutet:
/// `ProxyCommand` aus der Konfiguration kann den Namen einsetzen (`%r`).
pub(crate) fn user_ok(u: &str) -> bool {
    !u.starts_with('-') && !u.ends_with('\\') && u.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+' | '@' | '\\'))
}

impl Tunnel {
    /// `None` ohne Tunnel. `host` und `port`: der VNC-Server der Verbindung.
    pub fn of(v: &VncSettings, host: &str, port: u16) -> Option<Tunnel> {
        if !v.ssh_tunnel {
            return None;
        }
        let bare = |h: &str| h.trim().trim_start_matches('[').trim_end_matches(']').to_string();
        let (own, vnc) = (bare(&v.ssh_host), bare(host));
        // Ist der SSH-Server der VNC-Server selbst, lauscht der meist nur lokal
        let target = if own.is_empty() || own.eq_ignore_ascii_case(&vnc) { "127.0.0.1".to_string() } else { vnc.clone() };
        Some(Tunnel {
            host: if own.is_empty() { vnc } else { own },
            port: if v.ssh_port == 0 { 22 } else { v.ssh_port },
            user: v.ssh_user.trim().to_string(),
            key_file: key_path(v.ssh_key_file.trim().trim_matches('"')),
            password: Zeroizing::new(v.ssh_password.clone()),
            target: (target, port),
        })
    }

    /// Server und Port, zum Merken
    pub fn id(&self) -> String {
        format!("{}:{}", self.host.to_lowercase(), self.port)
    }

    /// Läuft der VNC-Server auf dem SSH-Server selbst? Dann ist die ganze Strecke verschlüsselt.
    pub fn whole_way(&self) -> bool {
        let t = &self.target.0;
        t.eq_ignore_ascii_case("localhost") || t.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback())
    }

    /// Name für Meldungen und Dialoge
    pub fn name(&self) -> String {
        if self.port == 22 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn args(&self) -> Result<Vec<String>, String> {
        if !host_ok(&self.host) {
            return Err(invalid(t("SSH-Host", "SSH host"), &self.host));
        }
        if !host_ok(&self.target.0) {
            return Err(invalid(t("Server", "server"), &self.target.0));
        }
        if !user_ok(&self.user) {
            return Err(invalid(t("SSH-Benutzer", "SSH user"), &self.user));
        }
        let mut a: Vec<String> = Vec::new();
        for o in COMMON_OPTIONS {
            a.extend(["-o".into(), (*o).into()]);
        }
        a.extend(["-o".into(), "ServerAliveInterval=15".into()]);
        let auth = |v: &str| ["-o".to_string(), format!("PreferredAuthentications={v}")];
        if !self.key_file.is_empty() {
            self.check_key()?;
            a.extend(["-o".into(), "IdentitiesOnly=yes".into(), "-i".into(), self.key_file.clone()]);
            a.extend(auth("publickey,keyboard-interactive,password"));
        } else if !self.password.is_empty() {
            // Sonst fragt ssh erst nach der Passphrase eines Schlüssels aus ~/.ssh
            a.extend(auth("password,keyboard-interactive,publickey"));
        }
        if !self.user.is_empty() {
            a.extend(["-l".into(), self.user.clone()]);
        }
        let target = if self.target.0.contains(':') { format!("[{}]", self.target.0) } else { self.target.0.clone() };
        // Sonst verlöre ein Aliasname seinen Port aus der Konfiguration
        if self.port != 22 {
            a.extend(["-p".into(), self.port.to_string()]);
        }
        a.extend(["-W".into(), format!("{target}:{}", self.target.1), "--".into(), self.host.clone()]);
        Ok(a)
    }

    fn check_key(&self) -> Result<(), String> {
        let f = &self.key_file;
        if !key_chars_ok(f) {
            return Err(invalid(t("Schlüsseldatei", "key file"), f));
        }
        if f.to_lowercase().ends_with(".ppk") {
            return Err(t(
                "SSH-Tunnel: ssh.exe kann PuTTY-Schlüssel (.ppk) nicht lesen. In PuTTYgen über \"Conversions\" als OpenSSH-Schlüssel speichern und diese Datei wählen.",
                "SSH tunnel: ssh.exe cannot read PuTTY keys (.ppk). Export it as an OpenSSH key in PuTTYgen (\"Conversions\") and choose that file.",
            )
            .into());
        }
        if !Path::new(f).is_file() {
            return Err(tf("SSH-Tunnel: Die Schlüsseldatei {} gibt es nicht.", "SSH tunnel: The key file {} does not exist.", &[f]));
        }
        Ok(())
    }

    /// Passt das hinterlegte Kennwort zu dieser Frage? Mit Schlüsseldatei ist es deren Passphrase und
    /// geht nie an den Server, ohne ist es das Kennwort des Benutzers dort.
    #[cfg(test)]
    fn stored_fits(&self, prompt: &str) -> bool {
        stored_fits(&self.password, &self.key_file, prompt)
    }
}

/// Passt das Kennwort zu dieser Frage? Mit Schlüsseldatei ist es deren Passphrase und geht nie an
/// den Server, ohne ist es das Kennwort des Benutzers dort.
pub(crate) fn stored_fits(password: &str, key_file: &str, prompt: &str) -> bool {
    if password.is_empty() {
        return false;
    }
    if !key_file.is_empty() {
        return asks_for_key(key_file, prompt);
    }
    match prompt.strip_prefix('(').and_then(|p| p.split_once(") ")) {
        // Frage des Servers (PAM). Alles andere (Einmalcode, neues Kennwort) fragt der Dialog
        Some((_, p)) => {
            let p = p.trim().trim_end_matches(':').trim().to_lowercase();
            matches!(p.as_str(), "password" | "passwort" | "kennwort") || p.starts_with("password for ") && !p.contains('\n')
        }
        None => prompt.ends_with("'s password: "),
    }
}

/// Fragt ssh nach der Passphrase genau dieser Schlüsseldatei?
pub(crate) fn asks_for_key(key_file: &str, prompt: &str) -> bool {
    // ssh kürzt den Pfad in der Frage auf 100 Byte
    let Some(p) = prompt.strip_prefix("Enter passphrase for key '").and_then(|p| p.trim_end().strip_suffix("':")) else { return false };
    let norm = |s: &str| s.replace('\\', "/").to_lowercase();
    let (asked, own) = (norm(p.trim_end_matches('\u{fffd}')), norm(key_file));
    !key_file.is_empty() && (asked == own || p.len() >= 97 && own.starts_with(&asked))
}

/// Darf der Pfad an `-i`? ssh setzt darin Platzhalter ein (%h, ${NAME}), und `-` am Anfang wäre eine Option.
pub(crate) fn key_chars_ok(f: &str) -> bool {
    !(f.starts_with('-') || f.contains('%') || f.contains("${") || f.chars().any(char::is_control))
}

/// `~/` am Anfang ist der Benutzerordner, wie bei ssh: so gilt ein Eintrag für mehrere Leute.
pub(crate) fn key_path(f: &str) -> String {
    match (f.strip_prefix("~/").or_else(|| f.strip_prefix("~\\")), std::env::var("USERPROFILE")) {
        (Some(rest), Ok(home)) => Path::new(&home).join(rest).display().to_string(),
        _ => f.to_string(),
    }
}

/// `ssh.exe` für den Tunnel und das Terminal, oder warum es keinen gibt.
pub(crate) fn find_exe() -> Result<PathBuf, String> {
    let Some(exe) = crate::tabs::requirements::ssh_path() else {
        return Err(t(
            "Für SSH fehlt ssh.exe. Der OpenSSH-Client ist ein optionales Feature von Windows.",
            "SSH needs ssh.exe, which is missing. The OpenSSH client is an optional feature of Windows.",
        )
        .into());
    };
    let exe = PathBuf::from(exe);
    check_version(&exe, crate::winutil::file_version(&exe)).map(|_| exe)
}

/// Ohne Versionsangabe (selbst gebaut) gilt die Datei als neu genug.
fn check_version(exe: &Path, version: Option<(u16, u16, u16, u16)>) -> Result<(), String> {
    match version {
        Some((a, b, ..)) if (a, b) < MIN_VERSION => Err(tf(
            "Für SSH ist {} zu alt (Version {}), nötig ist OpenSSH {} oder neuer.",
            "{} is too old for SSH (version {}), OpenSSH {} or later is required.",
            &[&exe.display().to_string(), &format!("{a}.{b}"), &format!("{}.{}", MIN_VERSION.0, MIN_VERSION.1)],
        )),
        _ => Ok(()),
    }
}

// ---- Prozess ---------------------------------------------------------------------------

/// Alle Prozesse des Tunnels (ssh, dessen Hilfsprogramme). Windows beendet sie mit dem letzten Handle,
/// also auch, wenn Remoteject abstürzt.
pub(crate) struct Job(OwnedHandle);

impl Job {
    pub(crate) fn new() -> std::io::Result<Job> {
        // SAFETY: neues Job-Objekt ohne Namen, gehört danach nur dieser Struktur; `info` hat die
        // übergebene Größe
        unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = Job(OwnedHandle::from_raw_handle(h as _));
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(h, JobObjectExtendedLimitInformation, &info as *const _ as _, std::mem::size_of_val(&info) as u32) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle() as HANDLE
    }

    fn add(&self, child: &Child) -> std::io::Result<()> {
        // SAFETY: beide Handles leben
        match unsafe { AssignProcessToJobObject(self.raw(), child.as_raw_handle() as HANDLE) } {
            0 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// Nimmt einen ohne `Child` gestarteten Prozess auf (ssh im ConPTY).
    pub(crate) fn add_pid(&self, pid: u32) -> std::io::Result<()> {
        // SAFETY: Handle wird geprüft und geschlossen, das Job-Handle lebt
        unsafe {
            let h = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if h.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let h = OwnedHandle::from_raw_handle(h as _);
            match AssignProcessToJobObject(self.raw(), h.as_raw_handle() as HANDLE) {
                0 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            }
        }
    }

    pub(crate) fn contains(&self, pid: u32) -> bool {
        // SAFETY: Handle wird geprüft und geschlossen
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let h = OwnedHandle::from_raw_handle(h as _);
            let mut yes = 0;
            IsProcessInJob(h.as_raw_handle() as HANDLE, self.raw(), &mut yes) != 0 && yes != 0
        }
    }

    pub(crate) fn kill(&self) {
        // SAFETY: eigenes Job-Objekt
        unsafe { TerminateJobObject(self.raw(), 1) };
    }
}

fn snapshot(what: u32) -> Option<OwnedHandle> {
    // SAFETY: Handle wird geprüft und gehört danach dem Aufrufer
    unsafe {
        let h = CreateToolhelp32Snapshot(what, 0);
        (h != INVALID_HANDLE_VALUE).then(|| OwnedHandle::from_raw_handle(h as _))
    }
}

/// Laufende Prozesse: (eigene Kennung, Kennung des Starters)
pub(crate) fn processes() -> Vec<(u32, u32)> {
    let mut v = Vec::new();
    let Some(s) = snapshot(TH32CS_SNAPPROCESS) else { return v };
    // SAFETY: `e` trägt seine Größe, das Handle lebt
    unsafe {
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of_val(&e) as u32;
        let mut more = Process32FirstW(s.as_raw_handle() as HANDLE, &mut e) != 0;
        while more {
            v.push((e.th32ProcessID, e.th32ParentProcessID));
            more = Process32NextW(s.as_raw_handle() as HANDLE, &mut e) != 0;
        }
    }
    v
}

/// Lässt einen angehalten gestarteten Prozess los.
pub(crate) fn resume(pid: u32) -> bool {
    let Some(s) = snapshot(TH32CS_SNAPTHREAD) else { return false };
    let mut done = false;
    // SAFETY: wie `processes`; das Handle des Threads wird geprüft und geschlossen
    unsafe {
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = std::mem::size_of_val(&e) as u32;
        let mut more = Thread32First(s.as_raw_handle() as HANDLE, &mut e) != 0;
        while more {
            if e.th32OwnerProcessID == pid {
                let h = OpenThread(THREAD_SUSPEND_RESUME, 0, e.th32ThreadID);
                if !h.is_null() {
                    let h = OwnedHandle::from_raw_handle(h as _);
                    done |= ResumeThread(h.as_raw_handle() as HANDLE) != u32::MAX;
                }
            }
            more = Thread32Next(s.as_raw_handle() as HANDLE, &mut e) != 0;
        }
    }
    done
}

pub struct SshRoute {
    tunnel: Tunnel,
    desk: Desk,
    wake: fn(),
    /// Vor allen anderen Argumenten: eigene known_hosts und keine Konfiguration des Benutzers
    #[cfg(test)]
    pub first: Vec<String>,
    /// Kennung des zuletzt gestarteten ssh
    #[cfg(test)]
    pub started: Arc<AtomicU32>,
    /// Anderes Programm statt ssh.exe
    #[cfg(test)]
    pub exe: Option<PathBuf>,
}

impl SshRoute {
    /// `desk`: dort holt die Oberfläche Fragen ab, `wake` weckt sie dafür.
    pub fn new(tunnel: Tunnel, desk: Desk, wake: fn()) -> SshRoute {
        SshRoute {
            tunnel,
            desk,
            wake,
            #[cfg(test)]
            first: Vec::new(),
            #[cfg(test)]
            started: Default::default(),
            #[cfg(test)]
            exe: None,
        }
    }

    fn command(&self) -> Result<Command, String> {
        let args = self.tunnel.args()?;
        #[cfg(test)]
        let exe = self.exe.clone().map_or_else(find_exe, Ok)?;
        #[cfg(not(test))]
        let exe = find_exe()?;
        let mut c = Command::new(exe);
        #[cfg(test)]
        c.args(&self.first);
        c.args(args);
        Ok(c)
    }

    /// Antwortet auf Fragen von `ssh`: einmal mit dem hinterlegten Kennwort, sonst der Benutzer.
    fn answers(&self, ssh: Arc<AtomicU32>, quit: impl Fn() -> bool + Send + 'static) -> impl FnMut(Request) -> Option<Zeroizing<String>> + Send + 'static {
        askpass_answerer(Stored::single(self.tunnel.password.clone(), self.tunnel.key_file.clone()), self.desk.clone(), self.wake, ssh, quit)
    }
}

/// Hinterlegte Antworten für ssh, jede höchstens einmal: `password` auf die Kennwortfrage des
/// Servers, `passphrase` auf die Frage nach der Passphrase von `key_file`.
pub(crate) struct Stored {
    pub password: Zeroizing<String>,
    pub key_file: String,
    pub passphrase: Zeroizing<String>,
}

impl Stored {
    /// Ein Kennwort wie beim Tunnel: mit Schlüsseldatei ist es deren Passphrase und geht nie an den
    /// Server, ohne ist es das Kennwort des Benutzers dort.
    pub fn single(password: Zeroizing<String>, key_file: String) -> Stored {
        if key_file.is_empty() {
            Stored { password, key_file, passphrase: Zeroizing::default() }
        } else {
            Stored { password: Zeroizing::default(), key_file, passphrase: password }
        }
    }
}

/// Antwortet auf Fragen von `ssh`: je Frage einmal mit dem Hinterlegten, sonst der Benutzer.
pub(crate) fn askpass_answerer(stored: Stored, desk: Desk, wake: fn(), ssh_pid: Arc<AtomicU32>, quit: impl Fn() -> bool + Send + 'static) -> impl FnMut(Request) -> Option<Zeroizing<String>> + Send + 'static {
    let key_file = stored.key_file;
    let (mut password, mut passphrase, mut seen) = (Some(stored.password), Some(stored.passphrase), HashSet::new());
    move |r: Request| {
        // Nur ein Hinweis ("Taste am Sicherheitsschlüssel drücken"): keine Antwort
        if r.hint == "none" {
            return None;
        }
        let (kind, again) = (kind(&r), !seen.insert(r.prompt.clone()));
        // Ein Sprungserver (ProxyJump) fragt über sein eigenes ssh: er bekommt es nicht
        let direct = || processes().contains(&(r.pid, ssh_pid.load(Ordering::SeqCst)));
        if kind == AskKind::Secret {
            if passphrase.as_ref().is_some_and(|p| stored_fits(p, &key_file, &r.prompt)) && direct() {
                return passphrase.take();
            }
            if password.as_ref().is_some_and(|p| stored_fits(p, "", &r.prompt)) && direct() {
                return password.take();
            }
        }
        desk.ask(Ask { kind, text: clean(&r.prompt), again }, wake, &quit)
    }
}

pub(crate) fn own_exe() -> std::io::Result<PathBuf> {
    // Praxistest mit der fertigen exe statt des Testprogramms
    #[cfg(test)]
    if let Some(p) = std::env::var_os("REMOTEJECT_ASKPASS_EXE") {
        return Ok(p.into());
    }
    std::env::current_exe()
}

/// Fehlerausgabe von ssh und ob sie vollständig ist
type ErrLog = Arc<Mutex<(Vec<u8>, bool)>>;

impl Route for SshRoute {
    fn open(&self, stop: &Stop) -> Result<Link, End> {
        let failed = |e: std::io::Error| End::Failed(tf("Der SSH-Tunnel lässt sich nicht starten: {}", "The SSH tunnel cannot be started: {}", &[&e.to_string()]));
        let mut cmd = self.command().map_err(End::Failed)?;
        // ssh liest SSH_ASKPASS in der ANSI-Codepage und deutet es als UTF-8, ein Umlaut im Pfad
        // scheitert: deshalb ohne Pfad, aus dem Ordner der exe
        let own = own_exe().map_err(failed)?;
        let (Some(dir), Some(name)) = (own.parent(), own.file_name().and_then(|n| n.to_str()).filter(|n| n.is_ascii())) else {
            return Err(End::Failed(t("Für den SSH-Tunnel darf der Dateiname der Remoteject.exe keine Umlaute oder Sonderzeichen enthalten.", "For the SSH tunnel the file name of Remoteject.exe must not contain special characters.").into()));
        };
        let job = Arc::new(Job::new().map_err(failed)?);
        let (up, ssh) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
        let quit = {
            let (stop, up) = (stop.clone(), up.clone());
            move || stop.is_set() || up.load(Ordering::SeqCst)
        };
        let env = {
            let job = job.clone();
            askpass::serve(quit.clone(), move |pid| job.contains(pid), self.answers(ssh.clone(), quit)).map_err(End::Failed)?
        };
        // Räumt bei einem Fehler auf: `stop` bleibt dabei unberührt, sonst ginge der Grund verloren
        let abort = |e| {
            up.store(true, Ordering::SeqCst);
            job.kill();
            failed(e)
        };
        // Angehalten, bis er im Job ist: so entkommt auch kein Kindprozess
        let mut child = cmd
            .env(askpass::ENV, env)
            .env("SSH_ASKPASS", format!(".\\{name}"))
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env_remove("SSH_ASKPASS_PROMPT")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()
            .map_err(abort)?;
        ssh.store(child.id(), Ordering::SeqCst);
        #[cfg(test)]
        self.started.store(child.id(), Ordering::SeqCst);
        if let Err(e) = job.add(&child) {
            let _ = child.kill();
            return Err(abort(e));
        }
        {
            let job = job.clone();
            stop.on_stop(move || job.kill());
        }
        let log = ErrLog::default();
        let ready = match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
            (Some(i), Some(o), Some(e)) => (collect(e, log.clone()) && resume(child.id())).then_some((i, o)),
            _ => None,
        };
        let Some((stdin, out)) = ready else {
            return Err(abort(std::io::Error::last_os_error()));
        };
        Ok(Link { read: Box::new(TunnelRead { out, child, log, up, stop: stop.clone(), tunnel: self.tunnel.clone() }), write: Box::new(stdin) })
    }
}

/// Liest die Fehlerausgabe, bis ssh endet, und behält den Anfang.
fn collect(mut from: impl Read + Send + 'static, log: ErrLog) -> bool {
    let run = move || {
        let mut buf = [0u8; 2048];
        while let Ok(n @ 1..) = from.read(&mut buf) {
            let mut l = lock(&log);
            let room = MAX_STDERR.saturating_sub(l.0.len()).min(n);
            l.0.extend_from_slice(&buf[..room]);
        }
        lock(&log).1 = true;
    };
    std::thread::Builder::new().name("vnc-ssh-err".into()).spawn(run).is_ok()
}

/// Was der VNC-Server schickt. Blockierendes Lesen endet mit ssh, und das beendet der Job.
struct TunnelRead {
    out: ChildStdout,
    child: Child,
    log: ErrLog,
    /// Das erste Byte des VNC-Servers ist da: der Tunnel steht, Fragen gibt es keine mehr
    up: Arc<AtomicBool>,
    stop: Stop,
    tunnel: Tunnel,
}

impl Read for TunnelRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Ok(n @ 1..) = self.out.read(buf) {
            self.up.store(true, Ordering::SeqCst);
            return Ok(n);
        }
        let until = Instant::now() + Duration::from_secs(3);
        let wait = || {
            let more = Instant::now() < until && !self.stop.is_set();
            if more {
                std::thread::sleep(Duration::from_millis(10));
            }
            more
        };
        let code = loop {
            match self.child.try_wait() {
                Ok(Some(s)) => break s.code(),
                Ok(None) if wait() => {}
                _ => {
                    let _ = self.child.kill();
                    break None;
                }
            }
        };
        while !lock(&self.log).1 && wait() {}
        // Ende mit 0: der VNC-Server hat geschlossen
        if code == Some(0) || self.stop.is_set() {
            return Ok(0);
        }
        let text = String::from_utf8_lossy(&lock(&self.log).0).into_owned();
        Err(match explain(&text, self.up.load(Ordering::SeqCst), &self.tunnel) {
            (text, true) => std::io::Error::other(text),
            (text, false) => std::io::Error::new(std::io::ErrorKind::PermissionDenied, text),
        })
    }
}

/// Meldung für den Benutzer aus der Fehlerausgabe von ssh und ob ein neuer Versuch lohnt (Netz oder
/// Server weg) oder nicht (abgelehnt, anderer Schlüssel, falsch eingerichtet).
fn explain(stderr: &str, up: bool, tunnel: &Tunnel) -> (String, bool) {
    let text = clean(stderr);
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let has = |s: &str| lines.iter().any(|l| l.contains(s));
    let (name, target) = (tunnel.name(), format!("{}:{}", tunnel.target.0, tunnel.target.1));
    if has("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        let find = |start: &str| lines.iter().find(|l| l.starts_with(start)).copied().unwrap_or("?");
        let new = find("SHA256:").trim_end_matches('.');
        let old = find("Offending ").rsplit_once(" in ").map_or("?", |(_, p)| p);
        let text = tf(
            "Der SSH-Server {} weist sich mit einem anderen Schlüssel aus als bisher. Entweder wurde er neu eingerichtet, oder jemand gibt sich für ihn aus. Die Verbindung wurde abgebrochen.\n\nNeuer Fingerabdruck: {}\nBisheriger Eintrag (Datei:Zeile): {}\n\nNur wenn die Änderung gewollt war: diese Zeile löschen und neu verbinden.",
            "The SSH server {} identifies itself with a different key than before. Either it was set up again, or someone is impersonating it. The connection was cancelled.\n\nNew fingerprint: {}\nPrevious entry (file:line): {}\n\nOnly if the change was intended: delete that line and connect again.",
            &[&name, new, old],
        );
        return (text, false);
    }
    let mut retry = false;
    let head = if has("ssh_askpass:") {
        tf("Der SSH-Tunnel zu {} konnte Remoteject nicht nach der Anmeldung fragen.", "The SSH tunnel to {} could not ask Remoteject for the sign-in.", &[&name])
    } else if has("Host key verification failed") {
        tf("Der Schlüssel des SSH-Servers {} ist nicht bestätigt.", "The key of the SSH server {} is not confirmed.", &[&name])
    } else if has("Permission denied (") || has("Too many authentication failures") {
        tf("Der SSH-Server {} hat die Anmeldung abgelehnt.", "The SSH server {} refused the sign-in.", &[&name])
    } else if has("administratively prohibited") {
        tf("Der SSH-Server {} erlaubt keine Weiterleitung (AllowTcpForwarding).", "The SSH server {} does not allow forwarding (AllowTcpForwarding).", &[&name])
    } else if has("Unable to negotiate") || has("Bad configuration option") {
        tf("Der SSH-Tunnel zu {} ist gescheitert.", "The SSH tunnel to {} failed.", &[&name])
    } else if has("Could not resolve hostname") {
        retry = true;
        tf("Der Name des SSH-Servers {} lässt sich nicht auflösen.", "The name of the SSH server {} cannot be resolved.", &[&name])
    } else if has("connect to host") || has("banner exchange: ") && (has("refused") || has("timed out")) {
        retry = true;
        tf("Der SSH-Server {} ist nicht erreichbar.", "The SSH server {} is not reachable.", &[&name])
    } else if has("open failed") {
        retry = true;
        tf("Der Tunnel steht, aber hinter dem SSH-Server {} antwortet an {} kein VNC-Server.", "The tunnel is up, but behind the SSH server {} no VNC server answers at {}.", &[&name, &target])
    } else if up {
        retry = true;
        tf("Die SSH-Verbindung zu {} ist abgebrochen.", "The SSH connection to {} was lost.", &[&name])
    } else {
        retry = true;
        tf("Der SSH-Tunnel zu {} ist gescheitert.", "The SSH tunnel to {} failed.", &[&name])
    };
    let noise = ["Warning: Permanently added", "Permission denied, please try again", "stdio forwarding failed"];
    let useful: Vec<&str> = lines.into_iter().filter(|l| !noise.iter().any(|n| l.starts_with(n))).collect();
    // Die letzte Zeile nennt den Grund, davor steht auch die Begrüßung des Servers. Warum ein Schlüssel
    // nicht zu lesen war, sagt ssh schon früher
    let last = useful.len().saturating_sub(1);
    let reason = |(i, l): (usize, &&str)| (i == last || l.starts_with("Load key ") || l.starts_with("ssh_askpass:")).then(|| l.chars().take(300).collect::<String>());
    let detail = useful.iter().enumerate().filter_map(reason).collect::<Vec<_>>().join("\n");
    (if detail.is_empty() { head } else { format!("{head}\n{detail}") }, retry)
}

#[cfg(test)]
#[path = "sshtest.rs"]
pub mod tests;
