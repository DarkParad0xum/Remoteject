//! Laufende Verbindungen: starten, als Tab einbetten, Größe nachführen, Ende erkennen,
//! automatisch neu verbinden. Ein Tab zeigt entweder ein eingehängtes Fremdfenster
//! (mstsc, PuTTY/ssh, VNC-Viewer, externe Anwendung), eine WebView2-Ansicht (Webseite,
//! eingebauter VNC-Viewer) oder das eingebaute SSH-Terminal (`term::TermTab`, von egui gezeichnet).

use crate::i18n::{t, tf};
use crate::model::*;
use crate::winutil::{self, Hwnd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct LaunchSpec {
    pub conn_id: String,
    pub name: String,
    pub host: String,
    pub protocol: Protocol,
    pub settings: ProtoSettings,
    pub username: String,
    pub password: String,
    pub domain: String,
    pub cred_extra: CredentialExtra,
    pub tab_size: (i32, i32),
    pub rdp_cfg: RdpConfig,
    pub vnc_cfg: VncConfig,
    pub putty_cfg: PuttyConfig,
    pub hyperv_vm: Option<String>,
    pub mac: String,
    pub description: String,
    /// Zusatzdaten: erst die des Elternordners, dann die der Verbindung (wie ReplaceArgs).
    pub extra: Vec<NameValue>,
    /// Nur die Zusatzdaten der Verbindung selbst ({CUSTOM:x} in Tastenfolgen)
    pub conn_extra: Vec<NameValue>,
    /// Gibt es Anmeldedaten? Ohne bleiben {USERNAME} {PASSWORD} {DOMAIN} als Text stehen.
    pub has_cred: bool,
    /// Darf das Konto das Kennwort dieser Verbindung sehen (`App::may_reveal_in`: alle außer
    /// Lesern, Leser nur im eigenen persönlichen Bereich)? Sonst kommt das
    /// Kennwort in keine Befehlszeile und in keine externe Anwendung (Leser-Sperre).
    pub may_reveal: bool,
    /// Eingebautes Terminal: in diesem Ordner des Servers beginnen. Leer: wo die Anmeldung landet.
    pub start_dir: String,
}

impl LaunchSpec {
    /// Benutzername und Kennwort zum Eintippen oder Einfüllen, mit dem jetzt gültigen OTP-Code,
    /// wenn die Zugangsdaten ihn an Kennwort oder Benutzername hängen (`otp_mode`).
    pub fn login(&self) -> (String, String) {
        let mode = self.cred_extra.otp_mode;
        match crate::otp::current_code(&self.cred_extra.otp_secret) {
            Some(code) if mode != crate::otp::MODE_FIELD => crate::otp::combine(&self.username, &self.password, &code, mode),
            _ => (self.username.clone(), self.password.clone()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessState {
    Starting,
    Connected,
    Closed,
}

/// Woher das eigene Vollbild einer RDP-Sitzung kam: dorthin geht "Wiederherstellen" zurück.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsFrom {
    /// Aus dem Tab (Kontextmenü, Strg+Alt+Pause im Tab, Art "Vollbild" beim Start): zurück in den Tab
    Tab,
    /// Aus dem gelösten Fenster: bleibt danach ein normales Fenster
    Window,
}

pub struct Session {
    pub id: u64,
    pub spec: LaunchSpec,
    pub title: String,
    pub pid: u32,
    pub hwnd: Option<Hwnd>,
    pub embed: bool,
    pub state: SessState,
    pub started: Instant,
    pub connected_at: Option<Instant>,
    pub min_wait: Duration,
    pub max_wait: Duration,
    pub window_class: Option<&'static str>,
    pub temp_files: Vec<PathBuf>,
    pub cred_host: Option<String>,
    pub reconnect: bool,
    pub user_closed: bool,
    /// VNC (eingebaut): der Fehler bleibt bei jedem Versuch derselbe, automatisches Wiederverbinden
    /// hört auf (`vnc::Fault`)
    pub no_retry: bool,
    /// "Beim Trennen abmelden": Abmeldung angestoßen
    pub logoff_requested: Option<Instant>,
    pub last_rect: Option<(i32, i32, i32, i32)>,
    /// Tab wurde gewählt: Tastaturfokus beim nächsten Einblenden in die Sitzung legen
    pub focus_pending: bool,
    pub error: Option<String>,
    pub putty_profile: Option<String>,
    pub skip_titles: Vec<&'static str>,
    #[cfg(windows)]
    pub web: Option<crate::web::WebTab>,
    /// VNC über den eingebauten Viewer
    #[cfg(windows)]
    pub vnc: Option<crate::vnc::VncTab>,
    /// SSH im eingebauten Terminal
    #[cfg(windows)]
    pub term: Option<crate::term::tab::TermTab>,
    /// Dateitransfer, von egui gezeichnet
    #[cfg(windows)]
    pub transfer: Option<Box<crate::transfer::TransferTab>>,
    /// RDP über das ActiveX-Steuerelement (statt mstsc.exe)
    #[cfg(windows)]
    pub rdp: Option<crate::rdp_ax::RdpAx>,
    /// Eigenes Fenster, in dem das Steuerelement gerade hängt (Modus Fenster oder gelöst). Steht
    /// nach `rdp`, damit beim Abbau erst das Steuerelement geht und dann sein Fenster.
    #[cfg(windows)]
    pub window: Option<crate::rdp_window::RdpWindow>,
    /// Soll das eigene Fenster zu sehen sein? Gesperrt nicht. Wird nur bei Änderung an Windows
    /// gegeben (sonst hebt jedes Zeigen Maximieren auf).
    pub window_shown: bool,
    /// Eigenes Fenster ist neu: beim ersten Zeigen nach vorn holen
    pub window_front: bool,
    /// Im eigenen Vollbild (auch während das Fenster nach dem Wegziehen der Leiste an der Maus
    /// hängt): woher es kam. `None` = nicht im Vollbild
    pub fs_from: Option<FsFrom>,
    /// Eigene Leiste im Vollbild angeheftet; überdauert den Weg zurück in den Tab
    pub bar_pinned: bool,
}

impl Session {
    pub fn is_web(&self) -> bool {
        #[cfg(windows)]
        {
            self.web.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Zeigt der Tab eine eigene Ansicht statt eines eingefangenen Fensters? VNC erst mit Bild, bis
    /// dahin steht dort "Verbindung wird aufgebaut".
    pub fn has_view(&self) -> bool {
        #[cfg(windows)]
        {
            self.web.is_some() || self.vnc.as_ref().is_some_and(|v| v.connected()) || self.term.as_ref().is_some_and(|t| t.shell().is_some()) || self.transfer.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Bleibt der Tab nach dem Ende stehen? Eingebautes Terminal mit Fehler, solange der Benutzer
    /// ihn nicht geschlossen hat: dort stehen Meldung und "Neu verbinden". Nur wenn eine Verbindung
    /// mit Reconnect nie zustande kam, geht der Tab: sie steht dann noch in `App::reconnect_ids`, und
    /// das automatische Neuverbinden öffnet einen neuen (die Liste leert sich beim ersten Verbinden).
    pub fn keeps_tab(&self) -> bool {
        #[cfg(windows)]
        {
            !self.user_closed && !(self.reconnect && self.connected_at.is_none()) && (self.term.as_ref().is_some_and(|t| t.failure_text().is_some()) || self.transfer.as_ref().is_some_and(|t| t.failure_text().is_some()))
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

/// Ersetzt Platzhalter: %hostname% %target% %name%
/// %username% %password% %domain% (dazu %port% %mac% %description% %id%), danach %<Zusatzdaten-Name>% (Ordner, dann Verbindung).
pub fn expand_placeholders(s: &str, spec: &LaunchSpec) -> String {
    expand_with(s, spec, &mut |_, v, _| v.to_string())
}

/// `value`: macht aus Name, Wert und dem Zeichen der Vorlage dahinter, was eingesetzt wird.
fn expand_with(s: &str, spec: &LaunchSpec, value: &mut dyn FnMut(&str, &str, Option<char>) -> String) -> String {
    if s.is_empty() {
        return String::new();
    }
    let port = match &spec.settings {
        ProtoSettings::Rdp(r) => r.port.to_string(),
        ProtoSettings::Putty(p) => p.port.to_string(),
        ProtoSettings::Vnc(v) => v.port.to_string(),
        ProtoSettings::Transfer(x) => x.port.to_string(),
        _ => String::new(),
    };
    let fixed = [
        ("hostname", spec.host.as_str()),
        ("target", &spec.host),
        ("name", &spec.name),
        ("username", &spec.username),
        ("password", &spec.password),
        ("domain", &spec.domain),
        ("port", &port),
        ("mac", &spec.mac),
        ("description", &spec.description),
        ("id", &spec.conn_id),
    ];
    // In einem Durchgang: Eingesetztes wird nicht noch einmal ersetzt, sonst zöge etwa ein
    // "%password%" in der Beschreibung das Kennwort in die Befehlszeile
    let vars: Vec<(&str, &str)> = fixed.into_iter().chain(spec.extra.iter().filter(|nv| !nv.name.is_empty()).map(|nv| (nv.name.as_str(), nv.value.as_str()))).collect();
    let mut out = String::new();
    let mut rest = s;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        match vars.iter().find_map(|(n, v)| Some((tail.strip_prefix(n)?.strip_prefix('%')?, n, v))) {
            Some((after, n, v)) => {
                out.push_str(&value(n, v, after.chars().next()));
                rest = after;
            }
            None => {
                out.push('%');
                rest = tail;
            }
        }
    }
    out + rest
}

/// Parameter einer externen Anwendung: wie `expand_placeholders`, aber ein eingesetzter Wert bleibt ein Wert. Die Anwendung legt ein
/// Administrator an, Name, Ziel und Anmeldedaten jeder Bearbeiter. Er schöbe ihr sonst mit einem Anführungszeichen weitere
/// Argumente unter. Eine Shell liest noch mehr Zeichen als Befehl, dort startet nichts, wenn eins davon im Wert steht.
pub fn expand_args(program: &str, s: &str, spec: &LaunchSpec) -> Result<String, String> {
    let name = program.trim().trim_matches('"').rsplit(['\\', '/']).next().unwrap_or_default().to_ascii_lowercase();
    let stem = name.strip_suffix(".exe").unwrap_or(&name);
    let special: &[char] = match stem {
        "powershell" | "pwsh" => &['"', '\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}', '\u{201c}', '\u{201d}', '\u{201e}', '&', '|', '<', '>', ';', '`', '$', '\r', '\n'],
        "cmd" => &['"', '&', '|', '<', '>', '\r', '\n'],
        _ if [".bat", ".cmd"].iter().any(|e| stem.ends_with(e)) => &['"', '&', '|', '<', '>', '\r', '\n'],
        _ => &[],
    };
    let mut refused = None;
    let mut safe = |name: &str, v: &str, next: Option<char>| {
        if v.contains(special) {
            refused.get_or_insert_with(|| name.to_string());
        }
        escape_value(v, next)
    };
    let out = expand_with(s, spec, &mut safe);
    match refused {
        Some(n) => Err(tf(
            "%{}% enthält ein Zeichen, das {} als Befehl lesen würde. Die Anwendung startet deshalb nicht.",
            "%{}% contains a character that {} would read as a command. The application therefore does not start.",
            &[&n, &name],
        )),
        None => Ok(out),
    }
}

/// Anführungszeichen maskiert, auch Schrägstriche davor und am Ende vor einem Anführungszeichen der Vorlage (wie `quote`).
fn escape_value(v: &str, next: Option<char>) -> String {
    let mut out = String::new();
    let mut slashes = 0;
    for ch in v.chars().filter(|c| !matches!(c, '\r' | '\n' | '\0')) {
        match ch {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        out.push(ch);
    }
    if next == Some('"') {
        out.extend(std::iter::repeat_n('\\', slashes));
    }
    out
}

/// Was eine Verbindung auf diesem PC zusätzlich tut. Sie kommt aus der gemeinsamen Datenbank und träfe jeden, der verbindet: vor dem
/// Start wird deshalb gefragt.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Consent {
    /// PuTTY startet ein weiteres Programm (`-proxycmd`): dessen Befehl
    Proxy(String),
    /// PuTTY schreibt sein Protokoll in eine Datei, die keine Textdatei ist: ihr Pfad. Den Inhalt bestimmt der Server, in einer
    /// Skriptdatei im Autostart wäre er ein Programm
    Log(String),
    /// Verbindung der Art Externe Anwendung: die Befehlszeile, ohne Kennwort
    Program(String),
}

impl Consent {
    /// Kennung zum Merken auf diesem PC
    pub fn id(&self) -> String {
        let (kind, text) = match self {
            Consent::Proxy(s) => ("proxy", s),
            Consent::Log(s) => ("log", s),
            Consent::Program(s) => ("program", s),
        };
        crate::dbfile::crypto::sha256(&[kind.as_bytes(), text.as_bytes()]).iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Muss vor dem Start gefragt werden? Siehe `Consent`.
pub fn needs_consent(spec: &LaunchSpec) -> Option<Consent> {
    if let ProtoSettings::ExtApp(e) = &spec.settings {
        let shown = LaunchSpec { password: if spec.password.is_empty() { String::new() } else { "****".into() }, ..spec.clone() };
        let part = |s: &str| expand_placeholders(s, &shown).trim().to_string();
        let mut text = part(&e.program);
        for s in [part(&e.params), part(&e.workdir)] {
            if !s.is_empty() {
                text += &format!("\n{s}");
            }
        }
        return (!text.is_empty()).then_some(Consent::Program(text));
    }
    runs_foreign_program(spec).map(Consent::Proxy).or_else(|| odd_log_file(spec).map(Consent::Log))
}

/// Protokolldatei von PuTTY, die keine Textdatei ist (`Consent::Log`).
fn odd_log_file(spec: &LaunchSpec) -> Option<String> {
    let ProtoSettings::Putty(p) = &spec.settings else { return None };
    if p.use_openssh || (p.uses_builtin() && term_ready().is_ok()) {
        return None;
    }
    let plain = |f: &str| {
        let name = f.rsplit(['\\', '/']).next().unwrap_or_default();
        !name.contains(':') && name.rsplit_once('.').is_some_and(|(_, e)| ["log", "txt"].iter().any(|x| e.eq_ignore_ascii_case(x)))
    };
    if !p.own_cmdline {
        let file = crate::proto_other::log_file(p, &spec.name, &spec.host);
        return (p.log_mode != 0 && p.profile.is_empty() && !file.trim().is_empty() && !plain(&file)).then_some(file);
    }
    let args = winutil::split_args(&p.cmdline);
    args.iter().enumerate().find_map(|(i, a)| {
        let low = a.to_ascii_lowercase();
        if !["-sessionlog", "-sshlog", "-sshrawlog"].iter().any(|o| low.contains(o)) {
            return None;
        }
        let file = a.split_once('=').map(|(_, v)| v.to_string()).or_else(|| args.get(i + 1).cloned()).unwrap_or_default();
        (!plain(&file)).then_some(if file.is_empty() { p.cmdline.trim().to_string() } else { file })
    })
}

/// Startet die eigene Befehlszeile einer PuTTY-Verbindung ein weiteres Programm (`-proxycmd`)?
/// Liefert dessen Befehl.
fn runs_foreign_program(spec: &LaunchSpec) -> Option<String> {
    let ProtoSettings::Putty(p) = &spec.settings else { return None };
    if !p.own_cmdline || p.use_openssh || (p.uses_builtin() && term_ready().is_ok()) {
        return None;
    }
    // Anführungszeichen mitten im Wort (-proxy"cmd") ändern für PuTTY nichts
    let args = winutil::split_args(&p.cmdline.replace("\\\"", "\u{1}"));
    let at = args.iter().position(|a| a.to_ascii_lowercase().contains("-proxycmd"))?;
    let same = args[at].split_once('=').map(|(_, v)| v.to_string());
    let cmd = same.or_else(|| args.get(at + 1).cloned()).unwrap_or_default().replace('\u{1}', "\"");
    Some(if cmd.trim().is_empty() { p.cmdline.trim().to_string() } else { cmd })
}

fn find_in_path(exe: &str) -> Option<String> {
    let path = std::env::var("PATH").ok()?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(exe);
        if p.is_file() {
            return Some(p.display().to_string());
        }
    }
    None
}

pub fn putty_exe(cfg: &PuttyConfig) -> Option<String> {
    if !cfg.putty_path.trim().is_empty() && std::path::Path::new(&cfg.putty_path).is_file() {
        return Some(cfg.putty_path.clone());
    }
    let local = winutil::exe_dir().join("putty.exe");
    if local.is_file() {
        return Some(local.display().to_string());
    }
    find_in_path("putty.exe")
}

/// Ab dieser PuTTY-Fassung geht das Kennwort über `-pwfile` statt `-pw` in der Befehlszeile.
pub const PUTTY_PWFILE: (u16, u16) = (0, 77);

/// Meldung für Leser, deren PuTTY kein `-pwfile` kennt (Leser-Sperre).
pub fn putty_too_old() -> &'static str {
    t("Für diese Verbindung wird PuTTY ab Version 0.77 gebraucht.", "This connection needs PuTTY 0.77 or later.")
}

fn putty_missing() -> &'static str {
    t("Putty.exe konnte im Programmverzeichnis nicht gefunden werden!", "Putty.exe could not be found in the program folder!")
}

/// Dateiversion von putty.exe (Versionsressource, bei 0.77 also (0, 77, 0, 0)).
fn putty_version(exe: &str) -> Option<(u16, u16, u16, u16)> {
    #[cfg(test)]
    {
        let _ = exe;
        test_hook::PUTTY_VERSION.with(|v| v.get())
    }
    #[cfg(not(test))]
    winutil::file_version(std::path::Path::new(exe))
}

/// Legt eine Datei mit Kennwort im Temp-Ordner des Programms an (nur neu, nie über eine fremde), lesbar nur für den eigenen Benutzer.
fn secret_file(content: &[u8], ext: &str) -> Result<PathBuf, String> {
    #[cfg(test)]
    if test_hook::FAIL_SECRET.with(|f| f.get()) {
        return Err("Kennwortdatei im Test nicht anlegbar".into());
    }
    crate::term::key::private_temp(content, ext)
}

/// Startet das Programm. Mit Kennwortdateien wird gewartet, bis es auf Eingaben wartet (dann hat
/// es seine Befehlszeile samt Dateien gelesen), höchstens 10 s.
fn launch(exe: &str, args: &str, dir: &str, admin: bool, secret_files: &[PathBuf]) -> Result<u32, String> {
    #[cfg(test)]
    {
        // Im Test startet nie ein echtes Programm
        let _ = (dir, admin);
        let files = secret_files.iter().map(|f| (f.clone(), f.is_file())).collect();
        test_hook::LAUNCHED.with(|v| v.borrow_mut().push((exe.to_string(), args.to_string(), files)));
        if test_hook::FAIL_START.with(|f| f.get()) {
            return Err("Start im Test gescheitert".into());
        }
        Ok(0)
    }
    #[cfg(not(test))]
    winutil::shell_execute_idle(exe, args, dir, admin, true, if secret_files.is_empty() { 0 } else { 10_000 })
}

#[cfg(test)]
pub(crate) mod test_hook {
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    thread_local! {
        /// Dateiversion, die `putty_version` im Test liefert
        pub static PUTTY_VERSION: Cell<Option<(u16, u16, u16, u16)>> = const { Cell::new(None) };
        /// Statt gestartet: (Programm, Befehlszeile, Kennwortdateien und ob es sie beim Start gab)
        pub static LAUNCHED: RefCell<Vec<(String, String, Vec<(PathBuf, bool)>)>> = const { RefCell::new(Vec::new()) };
        /// Die Kennwortdatei lässt sich nicht anlegen
        pub static FAIL_SECRET: Cell<bool> = const { Cell::new(false) };
        /// Der Start scheitert (wie ShellExecute ohne Programm)
        pub static FAIL_START: Cell<bool> = const { Cell::new(false) };
        /// Was `term_ready` im Test liefert (`None`: das echte `login::ssh_ready`)
        pub static SSH_READY: RefCell<Option<Result<PathBuf, String>>> = const { RefCell::new(None) };
    }
}

/// Reicht ssh.exe für das eingebaute Terminal? Sonst warum nicht.
fn term_ready() -> Result<(), String> {
    #[cfg(test)]
    if let Some(r) = test_hook::SSH_READY.with(|h| h.borrow().clone()) {
        return r.map(|_| ());
    }
    crate::term::login::ssh_ready().map(|_| ())
}

/// Wohin eine Verbindung im eingebauten Terminal geht, wenn ssh.exe dafür nicht reicht (fehlt oder
/// älter als 8.7): PuTTY, wenn es da ist; sonst wie bisher ohne PuTTY Windows-OpenSSH im
/// Konsolenfenster; fehlt auch ssh.exe ganz, eine Meldung im Tab.
#[derive(Debug, PartialEq)]
enum TermFallback {
    Putty,
    Console,
    Message,
}

fn term_fallback(putty: bool, ssh_present: bool) -> TermFallback {
    match (putty, ssh_present) {
        (true, _) => TermFallback::Putty,
        (false, true) => TermFallback::Console,
        (false, false) => TermFallback::Message,
    }
}

/// Ein Argument für eine Windows-Befehlszeile. Backslashes vor einem Anführungszeichen (auch vor dem
/// schließenden) werden verdoppelt, sonst endete das Argument dort nicht und der Rest gälte als
/// weitere Optionen.
pub fn quote(s: &str) -> String {
    if !s.is_empty() && !s.contains([' ', '\t', '\n', '\r', '"']) {
        return s.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in s.chars() {
        match ch {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        out.push(ch);
    }
    out.extend(std::iter::repeat_n('\\', slashes));
    out.push('"');
    out
}

/// Beginnt die Adresse mit http:// oder https://?
pub fn is_web_url(url: &str) -> bool {
    url.trim_start().split_once("://").is_some_and(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
}

pub struct Launch {
    pub exe: String,
    pub args: String,
    pub dir: String,
    pub admin: bool,
    pub embed: bool,
    pub min_wait: u32,
    pub max_wait: u32,
    pub window_class: Option<&'static str>,
    pub temp_files: Vec<PathBuf>,
    pub cred_host: Option<String>,
    pub web_url: Option<String>,
    pub putty_profile: Option<String>,
    pub skip_titles: Vec<&'static str>,
    /// RDP läuft über das eingebettete Steuerelement (`rdp_ax`)
    pub rdp_activex: bool,
    /// VNC läuft über den eingebauten Viewer (`vnc`)
    pub vnc_builtin: bool,
    /// SSH läuft im eingebauten Terminal (`term`)
    pub term_builtin: bool,
    /// Dateitransfer (`transfer`)
    pub transfer: bool,
    /// Das eingebaute Terminal geht nicht, `term_builtin` zeigt nur diese Meldung im Tab
    pub term_fail: Option<String>,
    /// Statt des eingebauten Terminals startet ein anderes Programm: Grund für das Logbuch
    pub term_note: Option<String>,
    /// Dateien mit Kennwort (PuTTY `-pwfile`, VNC-Optionsdatei der Leser): `Sessions::start`
    /// löscht sie, sobald das Programm sie gelesen hat
    pub secret_files: Vec<PathBuf>,
}

/// Baut den Startbefehl für eine Verbindung.
pub fn plan(spec: &LaunchSpec) -> Result<Launch, String> {
    let mut l = Launch {
        exe: String::new(),
        args: String::new(),
        dir: String::new(),
        admin: false,
        embed: true,
        min_wait: 0,
        max_wait: 20,
        window_class: None,
        temp_files: Vec::new(),
        cred_host: None,
        web_url: None,
        putty_profile: None,
        skip_titles: Vec::new(),
        rdp_activex: false,
        vnc_builtin: false,
        term_builtin: false,
        transfer: false,
        term_fail: None,
        term_note: None,
        secret_files: Vec::new(),
    };
    match &spec.settings {
        ProtoSettings::Transfer(_) => {
            if spec.host.trim().is_empty() {
                return Err(t("Es ist kein Server angegeben.", "No server is given.").into());
            }
            l.transfer = true;
        }
        ProtoSettings::Rdp(s) => {
            if let Some(vm) = &spec.hyperv_vm {
                l.exe = crate::proto_rdp::vmconnect_path();
                l.args = format!("{} {}", quote(&spec.host), quote(vm));
                l.embed = false;
                return Ok(l);
            }
            // Im Tab, im eigenen Fenster und im Vollbild über das Steuerelement: keine .rdp-Datei
            // (Warnung "Unbekannte Remoteverbindung"), Kennwort ohne Windows-Anmeldeverwaltung
            // (Credential Guard)
            #[cfg(windows)]
            if crate::rdp_ax::uses_activex(s) {
                l.rdp_activex = true;
                l.embed = true;
                return Ok(l);
            }
            let target = crate::proto_rdp::RdpTarget {
                host: &spec.host,
                port: s.port,
                username: &spec.username,
                domain: &spec.domain,
                tab_size: spec.tab_size,
                auto_reconnect: spec.rdp_cfg.auto_reconnect,
                high_dpi: spec.rdp_cfg.high_dpi,
                dpi: winutil::system_dpi(),
                primary_screen: winutil::primary_screen(),
            };
            let content = crate::proto_rdp::build_rdp_file(s, &target);
            let file = winutil::temp_dir().join(format!("{}.rdp", uuid::Uuid::new_v4()));
            // UTF-16 mit BOM wie von mstsc erwartet
            let mut bytes = vec![0xffu8, 0xfe];
            bytes.extend(content.encode_utf16().flat_map(|u| u.to_le_bytes()));
            std::fs::write(&file, bytes).map_err(|e| e.to_string())?;
            l.exe = crate::proto_rdp::mstsc_path();
            l.args = quote(&file.display().to_string());
            l.temp_files.push(file);
            l.embed = s.display.embedded();
            l.window_class = Some("TscShellContainerClass");
            l.max_wait = 60;
            if !crate::proto_rdp::is_windows_user(&spec.username) && !spec.password.is_empty() {
                let user = crate::proto_rdp::full_user(&spec.username, &spec.domain);
                if winutil::cred_write_termsrv(&spec.host, &user, &spec.password) {
                    l.cred_host = Some(spec.host.clone());
                }
            }
        }
        ProtoSettings::Putty(p) => {
            // Eingebautes Terminal: kein Programm, keine Datei und keine Befehlszeile, auch nicht für
            // Leser (es zeigt kein Kennwort). Was ausgewählt ist, startet; einzige Ausnahme ist ein
            // ssh.exe, das dafür nicht reicht
            if p.uses_builtin() {
                let host_given = || {
                    if spec.host.trim().is_empty() {
                        Err(t("Bitte einen Server angeben.", "Please enter a server."))
                    } else {
                        Ok(())
                    }
                };
                match term_ready() {
                    Ok(()) => {
                        host_given()?;
                        l.term_builtin = true;
                        return Ok(l);
                    }
                    Err(why) => match term_fallback(putty_exe(&spec.putty_cfg).is_some(), crate::tabs::requirements::ssh_path().is_some()) {
                        TermFallback::Message => {
                            host_given()?;
                            l.term_builtin = true;
                            l.term_fail = Some(why);
                            return Ok(l);
                        }
                        f => {
                            let instead = if f == TermFallback::Putty { "PuTTY" } else { t("Windows-OpenSSH im Konsolenfenster", "Windows OpenSSH in a console window") };
                            l.term_note = Some(tf("Das eingebaute Terminal geht hier nicht, es startet {}. {}", "The built-in terminal does not work here, {} starts instead. {}", &[instead, &why]));
                        }
                    },
                }
            }
            let putty = putty_exe(&spec.putty_cfg);
            let openssh = p.use_openssh || (putty.is_none() && p.proto == PuttyProto::Ssh && !p.own_cmdline);
            // Kennwort über -pwfile ab PuTTY 0.77, für alle Rollen. Ältere PuTTY kennen nur -pw in
            // der Befehlszeile, das bekommen nur Administratoren und Bearbeiter (Leser-Sperre).
            // Geprüft vor allem, was Dateien oder Profile anlegt.
            let with_pw = !openssh && putty.is_some() && !spec.password.is_empty() && p.proto == PuttyProto::Ssh;
            let pwfile = with_pw && putty.as_deref().and_then(putty_version).is_some_and(|v| (v.0, v.1) >= PUTTY_PWFILE);
            if with_pw && !pwfile && !spec.may_reveal {
                return Err(putty_too_old().into());
            }
            // Eine eigene Befehlszeile mit -pw zeigte das Kennwort ebenso (Leser-Sperre)
            if !openssh && !spec.may_reveal && p.own_cmdline && p.cmdline.split_whitespace().any(|a| a == "-pw") {
                return Err(t(
                    "Die eigene Befehlszeile dieser Verbindung enthält ein Kennwort (-pw), sie startet deshalb für Leser nicht.",
                    "The own command line of this connection contains a password (-pw), so it does not start for readers.",
                )
                .into());
            }
            if !openssh {
                if putty.is_none() {
                    return Err(putty_missing().into());
                }
                // Ziel nie als Option lesen lassen (Host aus Import oder fremder Datenbank)
                if spec.host.trim_start().starts_with('-') {
                    return Err(tf("Ungültiges Ziel: {}", "Invalid target: {}", &[&spec.host]));
                }
            }
            let dest = if spec.username.is_empty() { spec.host.clone() } else { format!("{}@{}", spec.username, spec.host) };
            // Ziel nie als Option lesen lassen (Host aus Import oder fremder Datenbank). Vor der
            // Schlüsseldatei, sonst bliebe sie liegen
            if openssh && dest.trim_start().starts_with('-') {
                return Err(tf("Ungültiges Ziel: {}", "Invalid target: {}", &[&dest]));
            }
            let (key_file, key_tmp) = crate::proto_other::ssh_key_path(&spec.cred_extra);
            if let Some(t) = key_tmp {
                l.temp_files.push(t);
            }
            if openssh {
                // Windows-eigenes OpenSSH in einem klassischen Konsolenfenster (conhost)
                let mut a = quote(&crate::tabs::requirements::ssh_path().unwrap_or_else(|| "ssh.exe".into()));
                if p.port != 0 && p.port != 22 {
                    a += &format!(" -p {}", p.port);
                }
                if !key_file.is_empty() {
                    a += &format!(" -i {}", quote(&key_file));
                }
                if p.compression {
                    a += " -C";
                }
                if p.x11_forward {
                    a += " -X";
                }
                if p.agent_forward {
                    a += " -A";
                }
                if p.keepalive > 0 {
                    a += &format!(" -o ServerAliveInterval={}", p.keepalive);
                }
                for fwd in p.local_forwards.split([';', '\n']).map(str::trim).filter(|s| !s.is_empty()) {
                    a += &format!(" -L {}", quote(fwd));
                }
                a += &format!(" {}", quote(&dest));
                l.exe = winutil::system_file("conhost.exe").display().to_string();
                l.args = a;
                l.window_class = Some("ConsoleWindowClass");
                return Ok(l);
            }
            let exe = putty.ok_or(putty_missing())?;
            // Kennwortdatei vor dem Profil: scheitert sie, bleibt nichts liegen
            let pw_file = match pwfile.then(|| secret_file(spec.password.as_bytes(), "pw")).transpose() {
                Ok(f) => f,
                Err(e) => {
                    for f in &l.temp_files {
                        let _ = std::fs::remove_file(f);
                    }
                    return Err(e);
                }
            };
            let mut a = String::new();
            // Eigene Kommandozeile roh, danach wie sonst Benutzer, Kennwort und Ziel
            if p.own_cmdline {
                a = p.cmdline.clone();
            } else if !p.profile.is_empty() {
                a = format!("-load {}", quote(&p.profile));
            } else if let Some(name) = crate::proto_other::create_putty_profile(p, &spec.name, &spec.host, &key_file) {
                a = format!("-load {name}");
                l.putty_profile = Some(name);
            } else {
                if p.port > 0 {
                    a += &format!(" -P {}", p.port);
                }
                // -1/-2 nur bei ausdrücklich SSH 1 oder 2
                match p.ssh_version {
                    1 => a += " -1",
                    2 => a += " -2",
                    _ => {}
                }
                if p.compression {
                    a += " -C";
                }
                a += &format!(" {}", p.proto.switch());
            }
            if !spec.username.is_empty() && p.proto == PuttyProto::Ssh {
                a += &format!(" -l {}", quote(&spec.username));
            }
            if let Some(f) = pw_file {
                a += &format!(" -pwfile {}", quote(&f.display().to_string()));
                l.secret_files.push(f);
            } else if with_pw {
                a += &format!(" -pw {}", quote(&spec.password));
            }
            a += &format!(" {}", quote(&spec.host));
            l.exe = exe;
            l.args = a.trim().to_string();
            l.window_class = Some("PuTTY");
        }
        // Eingebaut: kein Programm, keine Datei und keine Befehlszeile, auch nicht für Leser
        ProtoSettings::Vnc(v) if v.builtin => {
            if spec.host.trim().is_empty() {
                return Err(t("Bitte einen Server angeben.", "Please enter a server.").into());
            }
            l.vnc_builtin = true;
        }
        ProtoSettings::Vnc(v) => {
            let exe = match v.app {
                VncApp::TightVnc => spec.vnc_cfg.tightvnc_path.clone(),
                VncApp::UltraVnc => spec.vnc_cfg.ultravnc_path.clone(),
            };
            if exe.trim().is_empty() {
                return Err(t(
                    "Für diese Verbindung ist TightVNC oder UltraVNC gewählt, aber kein Pfad dazu eingetragen (Optionen > Einstellungen > Programme). Ohne fremdes Programm geht es mit der VNC-Anwendung \"Eingebaut\".",
                    "This connection uses TightVNC or UltraVNC, but no path to it is set (Options > Settings > Programs). Without another program, choose the VNC application \"Built-in\".",
                )
                .into());
            }
            if !std::path::Path::new(&exe).is_file() {
                return Err(t("VNC-Viewer nicht gefunden", "VNC viewer not found").into());
            }
            // Ziel nie als Option lesen lassen, es steht ohne Anführungszeichen in der Befehlszeile und als Zeile in der Datei
            if spec.host.starts_with(['-', '/']) || spec.host.contains(|c: char| c.is_whitespace() || c.is_control() || c == '"') {
                return Err(tf("Ungültiges Ziel: {}", "Invalid target: {}", &[&spec.host]));
            }
            // Leser-Sperre: das Kennwort steht für Leser nur in der Optionsdatei (VNC-Format), die
            // gleich nach dem Start wieder gelöscht wird; in eine eigene Datei kommt es nicht
            let hidden = !spec.may_reveal && !spec.password.is_empty();
            if hidden && v.use_own_file {
                return Err(t(
                    "Mit eigener VNC-Konfigurationsdatei startet diese Verbindung für Leser nicht, das Kennwort stünde sonst in der Befehlszeile.",
                    "With its own VNC configuration file this connection does not start for readers, the password would be on the command line.",
                )
                .into());
            }
            let file = if v.use_own_file {
                if !std::path::Path::new(&v.own_file).is_file() {
                    return Err(t("VNC-Konfigurationsdatei nicht gefunden", "VNC configuration file not found").into());
                }
                std::path::PathBuf::from(&v.own_file)
            } else if hidden {
                let pw = crate::proto_other::vnc_password_hex(&spec.password);
                let f = secret_file(crate::proto_other::vnc_options_file(v, &spec.host, Some(&pw)).as_bytes(), "vnc")?;
                l.secret_files.push(f.clone());
                f
            } else {
                let f = winutil::temp_dir().join(format!("{}.vnc", uuid::Uuid::new_v4()));
                std::fs::write(&f, crate::proto_other::vnc_options_file(v, &spec.host, None)).map_err(|e| e.to_string())?;
                l.temp_files.push(f.clone());
                f
            };
            let target = if v.port != 0 && v.port != 5900 { format!("{}::{}", spec.host, v.port) } else { spec.host.clone() };
            l.args = match v.app {
                VncApp::TightVnc if hidden => format!("{} -optionsfile=\"{}\"", target, file.display()),
                // Ohne Ziel: nur dann liest UltraVNC Ziel und Kennwort aus der Datei (m_connectionSpecified)
                VncApp::UltraVnc if hidden => format!("-config \"{}\" -nostatus", file.display()),
                VncApp::TightVnc if spec.password.is_empty() => format!("{} -optionsfile=\"{}\"", target, file.display()),
                VncApp::TightVnc => format!("{} -password=\"{}\" -optionsfile=\"{}\"", target, escape_value(&spec.password, Some('"')), file.display()),
                VncApp::UltraVnc => format!("{} -password \"{}\" -config \"{}\" -nostatus", target, escape_value(&spec.password, Some('"')), file.display()),
            };
            l.exe = exe;
            l.min_wait = v.min_wait.clamp(1, 60);
            l.max_wait = 60;
            l.skip_titles = vec!["Authenti", "Status"];
        }
        ProtoSettings::Web(w) => {
            let host = spec.host.trim();
            let url = if host.contains("://") {
                spec.host.clone()
            } else if host.parse::<std::net::Ipv6Addr>().is_ok() {
                format!("http://[{host}]")
            } else {
                format!("http://{}", spec.host)
            };
            // Der Standardbrowser geht über ShellExecute: "file://..." startete dort ein Programm
            if !is_web_url(&url) {
                return Err(tf("Keine Webadresse (http oder https): {}", "Not a web address (http or https): {}", &[&url]));
            }
            if w.display == 1 {
                l.exe = url;
                l.embed = false;
            } else {
                l.web_url = Some(url);
            }
        }
        ProtoSettings::ExtApp(e) => {
            if e.program.trim().is_empty() {
                return Err(t("Kein Programm angegeben", "No program specified").into());
            }
            if !spec.may_reveal && crate::extapps::uses_password_in(&e.program, &e.params, &e.workdir) {
                return Err(crate::extapps::refused_text(&spec.name));
            }
            l.exe = expand_placeholders(&e.program, spec);
            l.args = expand_placeholders(&e.params, spec);
            l.dir = expand_placeholders(&e.workdir, spec);
            l.embed = e.integrate;
            l.min_wait = e.min_wait;
            l.max_wait = e.max_wait.max(10);
        }
    }
    Ok(l)
}

/// Steuerelement ließ sich nicht anlegen: Sitzung mit Fehler beenden.
#[cfg(windows)]
fn rdp_failed(s: &mut Session, ev: &mut Vec<SessEvent>, e: String) {
    s.error = Some(e.clone());
    ev.push(SessEvent::Error(s.id, e));
    s.rdp = None;
    s.window = None;
    s.hwnd = None;
    s.state = SessState::Closed;
    ev.push(SessEvent::Closed { id: s.id, conn_id: s.spec.conn_id.clone(), seconds: 0, user_closed: s.user_closed });
}

/// Trennen: Fenster schließen bzw. Prozess beenden. Das Ende meldet immer der nächste `tick`.
fn close_session(s: &mut Session) {
    s.user_closed = true;
    #[cfg(windows)]
    if let Some(w) = s.web.take() {
        crate::web::retire(w);
        crate::web::wake();
        return;
    }
    // Das Ende meldet `tick` wie bei einem Programmfenster (Logbuch, Anwendungen danach)
    #[cfg(windows)]
    if let Some(v) = s.vnc.as_mut() {
        v.close();
        return;
    }
    // Ebenso beim Terminal. Ist es schon zu Ende (Tab mit Meldung), bleibt es dabei
    #[cfg(windows)]
    if let Some(tt) = s.term.as_mut() {
        if s.state != SessState::Closed {
            tt.close();
        }
        return;
    }
    #[cfg(windows)]
    if let Some(x) = s.transfer.as_mut() {
        if s.state != SessState::Closed {
            x.close();
        }
        return;
    }
    // Trennen meldet das Steuerelement über sein Ereignis, `tick` beendet dann die Sitzung und
    // schließt ihr eigenes Fenster
    #[cfg(windows)]
    if let Some(r) = s.rdp.as_mut() {
        if !r.disconnect() {
            r.abort();
        }
        return;
    }
    if let Some(h) = s.hwnd {
        winutil::close(h);
    } else {
        if s.pid != 0 {
            winutil::kill_process(s.pid);
        }
        // Ohne Fenster ist die Sitzung damit zu Ende, auch wenn sich der Prozess nicht beenden ließ
        // (als Administrator gestartet) oder es nie einen gab (Webseite im Standardbrowser)
        s.pid = 0;
        #[cfg(windows)]
        crate::web::wake();
    }
}

/// Eigenes Fenster für eine RDP-Sitzung, Titel "{Name} - {Host}", erst einmal unsichtbar: `tick`
/// zeigt es, sobald das Steuerelement darin seinen Platz hat. Bei Art "Vollbild" heißt Maximieren
/// dort zurück ins Vollbild.
#[cfg(windows)]
fn open_window(spec: &LaunchSpec, client: (i32, i32), near: Hwnd) -> Result<crate::rdp_window::RdpWindow, String> {
    let fs_session = matches!(&spec.settings, ProtoSettings::Rdp(r) if r.display == RdpDisplay::Fullscreen);
    crate::rdp_window::RdpWindow::create(&format!("{} - {}", spec.name, spec.host), client, near, false, fs_session)
}

/// Sitzung aus dem Tab in ein eigenes Fenster hängen: Innenmaß der bisherigen Tabfläche, ohne die
/// die eingetragene Auflösung; das Fenster steht mittig auf dem Monitor von `near`. Die
/// Verbindung bleibt bestehen.
#[cfg(windows)]
fn detach_window(s: &mut Session, near: Hwnd) -> Result<(), String> {
    let client = match (s.last_rect, &s.spec.settings) {
        (Some(r), _) if r.2 > 0 && r.3 > 0 => (r.2, r.3),
        (_, ProtoSettings::Rdp(r)) => crate::rdp_window::client_size(&r.resolution),
        _ => crate::rdp_window::client_size(""),
    };
    let mut w = open_window(&s.spec, client, near)?;
    w.set_bar_pinned(s.bar_pinned);
    if let Some(rdp) = s.rdp.as_mut() {
        rdp.reparent(w.hwnd());
    }
    s.window = Some(w);
    s.window_shown = false;
    s.window_front = true;
    s.embed = false;
    Ok(())
}

/// Eigenes Vollbild: das Sitzungsfenster randlos über den Monitor von `on` (0: den, auf dem das
/// Fenster steht), mit eigener Leiste; dem Steuerelement Bescheid geben und die Gegenstelle an die
/// Monitorgröße anpassen. Schon im Vollbild: auf diesen Monitor umsetzen.
#[cfg(windows)]
fn go_fullscreen(s: &mut Session, on: Hwnd) {
    let Some(w) = s.window.as_mut() else { return };
    let mon = crate::rdp_window::monitor_rect(if on != 0 { on } else { w.hwnd() });
    w.enter_fullscreen(mon, Some(&s.spec.name));
    if let Some(rdp) = s.rdp.as_mut() {
        rdp.set_fullscreen(true);
        rdp.fit_fullscreen((mon.2 - mon.0, mon.3 - mon.1));
        rdp.focus();
    }
}

/// Nur das Fenster aus dem Vollbild nehmen (Rahmen, Platz wie davor); die Herkunft bleibt.
/// `for_drag`: Leiste weggezogen, das Fenster kommt immer in normaler Größe (hängt gleich an der
/// Maus), ein vorher maximiertes merkt sich das für später.
#[cfg(windows)]
fn leave_fullscreen_window(s: &mut Session, for_drag: bool) {
    if let Some(rdp) = s.rdp.as_mut() {
        rdp.set_fullscreen(false);
    }
    if let Some(w) = s.window.as_mut() {
        if for_drag {
            w.leave_fullscreen_for_drag();
        } else {
            w.leave_fullscreen();
        }
    }
}

/// Ins eigene Vollbild. Hängt die Sitzung im Tab, wird sie erst in ein eigenes Fenster gelöst und
/// geht auf den Monitor des Hauptfensters `host` (Herkunft Tab); hängt sie schon im Fenster, auf
/// dessen Monitor (Herkunft Fenster, außer sie kam ohnehin aus dem Tab).
#[cfg(windows)]
fn fullscreen_session(s: &mut Session, host: Option<Hwnd>) -> Result<(), String> {
    if s.window.is_none() {
        let near = host.unwrap_or(0);
        detach_window(s, near)?;
        s.fs_from = Some(FsFrom::Tab);
        go_fullscreen(s, near);
    } else {
        s.fs_from.get_or_insert(FsFrom::Window);
        go_fullscreen(s, 0);
        // Aus dem Kontextmenü ist das Hauptfenster vorn: das Vollbild gehört davor. Ein noch nicht
        // gezeigtes Fenster holt `tick` beim ersten Zeigen nach vorn
        if let (true, Some(w)) = (s.window_shown, s.window.as_ref()) {
            show_window(w, true, true, s.rdp.as_ref().is_some_and(|r| r.is_offline()));
        }
    }
    Ok(())
}

/// Vollbild verlassen ("Wiederherstellen" der Leiste, Strg+Alt+Pause): aus dem Tab gekommen zurück
/// in den Tab (`true`), aus dem Fenster gekommen bleibt es ein normales Fenster. Ohne bekanntes
/// Hauptfenster bleibt auch eine Sitzung aus dem Tab im Fenster.
#[cfg(windows)]
fn exit_fullscreen(s: &mut Session, host: Option<Hwnd>) -> bool {
    if s.fs_from == Some(FsFrom::Tab) && redock_session(s, host) {
        return true;
    }
    s.fs_from = None;
    leave_fullscreen_window(s, false);
    false
}

/// Eigenes Fenster zeigen (`front`: dazu nach vorn holen und aktivieren) oder ausblenden. Im Test
/// erscheint nie ein Fenster auf dem Desktop, dort zählt nur der gewünschte Zustand
/// (`Session::window_shown`).
#[cfg(windows)]
fn show_window(w: &crate::rdp_window::RdpWindow, visible: bool, front: bool, offline: bool) {
    // `offline`: Sitzung nur für Bildschirmfotos, ihr Fenster bleibt ebenso unsichtbar
    if (cfg!(test) || offline) && visible {
        return;
    }
    w.set_visible(visible);
    if front {
        w.to_front();
    }
}

/// Steuerelement zurück ins Hauptfenster `host`, eigenes Fenster zu. Ohne bekanntes Hauptfenster
/// bleibt es, wo es ist (sonst ginge es mit dem Fenster unter). `true` = zurückgeholt.
#[cfg(windows)]
fn redock_session(s: &mut Session, host: Option<Hwnd>) -> bool {
    let Some(w) = s.window.as_ref() else { return false };
    if host.is_none() && s.rdp.as_ref().is_some_and(|r| r.hwnd() != 0) {
        return false;
    }
    // Aus dem Vollbild direkt zurück, ohne das Fenster erst wiederherzustellen (es geht ohnehin zu)
    let was_fullscreen = w.is_fullscreen();
    s.bar_pinned = w.bar_pinned();
    s.fs_from = None;
    if let Some(rdp) = s.rdp.as_mut() {
        if was_fullscreen {
            rdp.set_fullscreen(false);
        }
        if let Some(h) = host {
            rdp.reparent(h);
        }
    }
    s.window = None;
    s.window_shown = false;
    s.embed = true;
    s.focus_pending = true;
    true
}

#[cfg(not(windows))]
fn redock_session(_s: &mut Session, _host: Option<Hwnd>) -> bool {
    false
}

/// Ansicht in der Tabfläche `r` zeigen oder ausblenden, mit Löchern für Menüs und Dialoge, und den
/// Fokus hineinlegen, wenn der Tab gerade gewählt wurde.
#[cfg(windows)]
fn show_pane(pane: &mut crate::web::Pane, r: (i32, i32, i32, i32), show: bool, cut: &[(i32, i32, i32, i32)], input_locked: bool, focus_pending: &mut bool) {
    pane.place(r, show);
    pane.set_holes(if show { crate::rdp_ax::holes_in(r, cut) } else { Vec::new() });
    pane.set_input(!input_locked);
    if show && !input_locked && std::mem::take(focus_pending) {
        pane.focus();
    }
}

pub struct Sessions {
    pub list: Vec<Session>,
    next_id: u64,
    /// Hauptfenster aus dem letzten `tick`: Ziel beim Zurückholen, Monitor für neue Fenster
    host: Option<Hwnd>,
    /// Ereignisse aus `redock` und `undock`, die der nächste `tick` mitliefert
    queued: Vec<SessEvent>,
    /// Flächen offener Menüs und Overlays (physische Pixel, Innenfläche des Hauptfensters), die
    /// `tick` aus Sitzungen im Tab ausschneidet (`set_cutouts`)
    cut: Vec<(i32, i32, i32, i32)>,
    /// Ein Dialog ist offen: Sitzungen im Tab bleiben sichtbar, nehmen aber keine Eingaben an
    input_locked: bool,
    /// Weckt die Oberfläche, wenn im Hintergrund etwas fertig ist (Dateitransfer)
    ctx: egui::Context,
}

pub enum SessEvent {
    Connected(u64),
    Closed { id: u64, conn_id: String, seconds: i64, user_closed: bool },
    Error(u64, String),
    /// Sitzung hängt wieder im Tab: die App wählt den Tab. `from_window`: ausgelöst im eigenen
    /// Fenster (Systemmenü), dann holt die App auch das Hauptfenster nach vorn
    Redocked { id: u64, from_window: bool },
    /// Hinweis fürs Logbuch (Klasse "Warning") ohne Meldung an den Benutzer: das eingebaute
    /// Terminal geht nicht, ein anderes Programm startet; die Mitschrift wird nicht geschrieben
    Notice(u64, String),
    /// Nur für die Statuszeile (`true`: Warnung): was aus dem Einfüllen der Anmeldedaten wurde
    Status(u64, bool, String),
}

impl Default for Sessions {
    fn default() -> Self {
        Sessions { list: Vec::new(), next_id: 1, host: None, queued: Vec::new(), cut: Vec::new(), input_locked: false, ctx: egui::Context::default() }
    }
}

impl Sessions {
    pub fn new(ctx: egui::Context) -> Self {
        Sessions { ctx, ..Default::default() }
    }

    /// Flächen für den nächsten `tick`: RDP und Webseiten im Tab bleiben sichtbar und bekommen dort
    /// ein Loch, eingefangene Programmfenster (PuTTY, VNC) werden ausgeblendet, sobald eine Fläche
    /// über ihnen liegt.
    pub fn set_cutouts(&mut self, cut: Vec<(i32, i32, i32, i32)>) {
        self.cut = cut;
    }

    /// Während eines Dialogs: RDP und Webseiten im Tab nehmen keine Eingaben an.
    pub fn set_input_locked(&mut self, on: bool) {
        self.input_locked = on;
    }

    pub fn start(&mut self, spec: LaunchSpec, reconnect: bool) -> Result<u64, String> {
        let l = plan(&spec)?;
        // Kommt keine Sitzung zustande, räumt niemand sonst auf (Schlüssel, Kennwort bei Windows)
        let (files, cred_host, profile) = (l.temp_files.clone(), l.cred_host.clone(), l.putty_profile.clone());
        let r = self.start_planned(spec, l, reconnect);
        if r.is_err() {
            for f in &files {
                let _ = std::fs::remove_file(f);
            }
            if let Some(h) = &cred_host {
                winutil::cred_delete_termsrv(h);
            }
            if let Some(p) = &profile {
                crate::proto_other::remove_putty_profile(p);
            }
        }
        r
    }

    fn start_planned(&mut self, spec: LaunchSpec, l: Launch, reconnect: bool) -> Result<u64, String> {
        let id = self.next_id;
        self.next_id += 1;
        let title = spec.name.clone();
        let mut s = Session {
            id,
            spec,
            title,
            pid: 0,
            hwnd: None,
            embed: l.embed,
            state: SessState::Starting,
            started: Instant::now(),
            connected_at: None,
            min_wait: Duration::from_secs(l.min_wait as u64),
            max_wait: Duration::from_secs(l.max_wait as u64),
            window_class: l.window_class,
            temp_files: l.temp_files,
            cred_host: l.cred_host,
            reconnect,
            user_closed: false,
            no_retry: false,
            logoff_requested: None,
            last_rect: None,
            focus_pending: false,
            error: None,
            putty_profile: l.putty_profile,
            skip_titles: l.skip_titles,
            #[cfg(windows)]
            web: None,
            #[cfg(windows)]
            vnc: None,
            #[cfg(windows)]
            term: None,
            #[cfg(windows)]
            transfer: None,
            #[cfg(windows)]
            rdp: None,
            #[cfg(windows)]
            window: None,
            window_shown: false,
            window_front: false,
            fs_from: None,
            bar_pinned: true,
        };
        if let Some(note) = l.term_note {
            self.queued.push(SessEvent::Notice(id, note));
        }
        #[cfg(windows)]
        if l.term_builtin {
            s.term = crate::term::tab::TermTab::pending(&s.spec, &winutil::data_dir());
            match (s.term.as_mut(), l.term_fail) {
                (Some(tt), Some(why)) => tt.fail(why),
                (Some(_), None) => {}
                (None, _) => return Err(t("Das eingebaute Terminal gibt es für diese Verbindung nicht.", "The built-in terminal is not available for this connection.").into()),
            }
            s.embed = true;
            s.focus_pending = true;
            self.list.push(s);
            return Ok(id);
        }
        #[cfg(windows)]
        if l.transfer {
            s.transfer = crate::transfer::TransferTab::pending(&s.spec, &self.ctx).map(Box::new);
            s.embed = true;
            self.list.push(s);
            return Ok(id);
        }
        if l.vnc_builtin {
            #[cfg(windows)]
            {
                s.vnc = crate::vnc::VncTab::pending(&s.spec);
            }
            s.embed = true;
            // Steht das Bild, gehen Tasten in die Sitzung
            s.focus_pending = true;
            self.list.push(s);
            return Ok(id);
        }
        #[cfg(windows)]
        if l.rdp_activex {
            s.rdp = Some(crate::rdp_ax::RdpAx::pending(s.spec.clone()));
            // Modus Fenster: die Sitzung beginnt gleich im eigenen Fenster, Innenmaß aus der Auflösung
            let display = match &s.spec.settings {
                ProtoSettings::Rdp(r) => Some(r.display),
                _ => None,
            };
            if let (Some(RdpDisplay::Window), ProtoSettings::Rdp(r)) = (display, &s.spec.settings) {
                let client = crate::rdp_window::client_size(&r.resolution);
                s.window = Some(open_window(&s.spec, client, self.host.unwrap_or(0))?);
                s.window_front = true;
                s.embed = false;
            }
            // Art "Vollbild": gleich im eigenen Fenster im Vollbild auf dem Monitor des
            // Hauptfensters, damit das Steuerelement schon in Monitorgröße entsteht; "Wiederherstellen"
            // bringt die Sitzung in ihren Tab
            if display == Some(RdpDisplay::Fullscreen) {
                fullscreen_session(&mut s, self.host)?;
            }
            self.list.push(s);
            return Ok(id);
        }
        if let Some(url) = l.web_url {
            #[cfg(windows)]
            {
                let bar = matches!(&s.spec.settings, ProtoSettings::Web(w) if w.address_bar);
                s.web = Some(crate::web::WebTab::pending(url, bar));
            }
            #[cfg(not(windows))]
            {
                winutil::open_url(&url);
            }
            s.embed = true;
        } else {
            let started = launch(&l.exe, &l.args, &l.dir, l.admin, &l.secret_files);
            // Kennwortdateien gleich wieder weg, auch wenn der Start scheiterte
            for f in &l.secret_files {
                let _ = std::fs::remove_file(f);
            }
            s.pid = started?;
            if !s.embed {
                // eigenes Fenster: Tab zeigt nur einen Hinweis
            }
        }
        self.list.push(s);
        Ok(id)
    }

    /// Auflösung einer angemeldeten RDP-Sitzung am Server und, wenn ihr Bild gestreckt wird, die
    /// Fläche, auf der es steht (Tab oder eigenes Fenster). `None` bei allem anderen.
    #[cfg(windows)]
    pub fn resolution(&self, id: u64) -> Option<((i32, i32), Option<(i32, i32)>)> {
        let s = self.get(id).filter(|s| s.state != SessState::Closed)?;
        let rdp = s.rdp.as_ref()?;
        let size = rdp.resolution()?;
        let area = s.window.as_ref().map(|w| w.client_rect()).or(s.last_rect);
        Some((size, area.filter(|r| rdp.stretches() && r.2 > 0 && r.3 > 0).map(|r| (r.2, r.3))))
    }

    #[cfg(not(windows))]
    pub fn resolution(&self, _id: u64) -> Option<((i32, i32), Option<(i32, i32)>)> {
        None
    }

    /// Bildschirmfoto (`REMOTEJECT_DIALOG=rdpdetached`): RDP-Sitzung über das Steuerelement, die nie
    /// verbindet und deren Fenster nie erscheint. Nur für `spec`s, die das Steuerelement nutzen.
    #[cfg(windows)]
    pub fn start_offline(&mut self, spec: LaunchSpec) -> Result<u64, String> {
        let id = self.start(spec, false)?;
        match self.get_mut(id) {
            Some(s) if s.rdp.is_some() => s.rdp = Some(crate::rdp_ax::RdpAx::offline(s.spec.clone())),
            _ => {
                self.remove(id);
                return Err(t("Keine RDP-Sitzung über das Steuerelement", "Not an RDP session using the control").into());
            }
        }
        Ok(id)
    }

    /// Foto (`REMOTEJECT_DIALOG=terminal`): Sitzung mit fertigem Terminal ohne Prozess. Verbindet nie und
    /// startet nichts: ginge das eingebaute Terminal für die Verbindung nicht, gibt es einen Fehler.
    #[cfg(windows)]
    pub fn start_demo_term(&mut self, spec: LaunchSpec) -> Result<u64, String> {
        let tab = crate::term::tab::TermTab::demo(&spec, &winutil::data_dir()).ok_or(t("Kein eingebautes Terminal", "No built-in terminal"))?;
        let l = plan(&spec)?;
        for f in l.secret_files.iter().chain(&l.temp_files) {
            let _ = std::fs::remove_file(f);
        }
        if !l.term_builtin {
            return Err(t("Das eingebaute Terminal geht hier nicht", "The built-in terminal does not work here").into());
        }
        let id = self.start(spec, false)?;
        match self.get_mut(id) {
            Some(s) if s.term.is_some() => {
                s.term = Some(tab);
                s.state = SessState::Connected;
                s.connected_at = Some(Instant::now());
                Ok(id)
            }
            _ => Err(t("Keine Terminal-Sitzung", "Not a terminal session").into()),
        }
    }

    #[cfg(windows)]
    pub fn vnc_mut(&mut self, id: u64) -> Option<&mut crate::vnc::VncTab> {
        self.get_mut(id)?.vnc.as_mut()
    }

    /// VNC im selben Tab neu verbinden (eingebauter Viewer). Zugangsdaten und Einstellungen bleiben
    /// die vom Start der Sitzung.
    #[cfg(windows)]
    pub fn vnc_reconnect(&mut self, id: u64) {
        let Some(s) = self.get_mut(id) else { return };
        if s.vnc.is_none() || s.state == SessState::Closed {
            return;
        }
        s.vnc = crate::vnc::VncTab::pending(&s.spec);
        s.state = SessState::Starting;
        s.started = Instant::now();
        s.focus_pending = true;
    }

    #[cfg(windows)]
    pub fn term_mut(&mut self, id: u64) -> Option<&mut crate::term::tab::TermTab> {
        self.get_mut(id)?.term.as_mut()
    }

    /// Eingebautes Terminal im selben Tab neu verbinden, auch nach dem Ende mit Fehler (der Tab
    /// bleibt dann stehen). Anmeldedaten und Einstellungen bleiben die vom Start der Sitzung.
    #[cfg(windows)]
    pub fn term_reconnect(&mut self, id: u64) {
        let Some(s) = self.get_mut(id) else { return };
        let Some(tt) = s.term.as_mut() else { return };
        tt.reconnect();
        s.state = SessState::Starting;
        s.started = Instant::now();
        s.connected_at = None;
        s.user_closed = false;
        s.error = None;
        s.focus_pending = true;
    }

    #[cfg(windows)]
    pub fn transfer_mut(&mut self, id: u64) -> Option<&mut crate::transfer::TransferTab> {
        self.get_mut(id)?.transfer.as_deref_mut()
    }

    /// Dateitransfer im selben Tab neu verbinden. Ordner und Warteschlange bleiben.
    #[cfg(windows)]
    pub fn transfer_reconnect(&mut self, id: u64) {
        let Some(s) = self.get_mut(id) else { return };
        let Some(x) = s.transfer.as_mut() else { return };
        x.reconnect();
        s.state = SessState::Starting;
        s.started = Instant::now();
        s.connected_at = None;
        s.user_closed = false;
        s.error = None;
    }

    /// Der Tab der Sitzung wurde gewählt: Tasten sollen danach in die Sitzung gehen.
    pub fn request_focus(&mut self, id: u64) {
        if let Some(s) = self.list.iter_mut().find(|s| s.id == id) {
            s.focus_pending = true;
        }
    }

    pub fn get(&self, id: u64) -> Option<&Session> {
        self.list.iter().find(|s| s.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Session> {
        self.list.iter_mut().find(|s| s.id == id)
    }

    pub fn for_connection(&self, conn_id: &str) -> Vec<u64> {
        self.list.iter().filter(|s| same_id(&s.spec.conn_id, conn_id) && s.state != SessState::Closed).map(|s| s.id).collect()
    }

    /// Trennen: Fenster schließen bzw. Prozess beenden.
    pub fn close(&mut self, id: u64) {
        if let Some(s) = self.get_mut(id) {
            close_session(s);
        }
    }

    /// Fenster aus dem Tab lösen (Docking aus). RDP über das Steuerelement: eigenes Fenster mit
    /// dem Innenmaß der bisherigen Tabfläche, das Steuerelement wird hineingehängt; die Verbindung
    /// bleibt bestehen.
    pub fn undock(&mut self, id: u64) {
        #[cfg(windows)]
        if self.get(id).is_some_and(|s| s.rdp.is_some()) {
            self.undock_rdp(id);
            return;
        }
        if let Some(s) = self.get_mut(id) {
            if let Some(h) = s.hwnd {
                winutil::release(h);
            }
            s.embed = false;
        }
    }

    #[cfg(windows)]
    fn undock_rdp(&mut self, id: u64) {
        let near = self.host.unwrap_or(0);
        let Some(s) = self.get_mut(id) else { return };
        if s.window.is_some() || s.state == SessState::Closed {
            return;
        }
        if let Err(e) = detach_window(s, near) {
            self.queued.push(SessEvent::Error(id, e));
        }
    }

    /// Eigenes Vollbild für eine RDP-Sitzung über das Steuerelement (Tab-Kontextmenü "Vollbild"):
    /// im Tab erst lösen, dann Vollbild auf dem Monitor des Hauptfensters, "Wiederherstellen"
    /// bringt sie zurück in den Tab; im eigenen Fenster Vollbild auf dessen Monitor,
    /// "Wiederherstellen" lässt das Fenster stehen.
    pub fn fullscreen(&mut self, id: u64) {
        #[cfg(windows)]
        {
            let host = self.host;
            let Some(s) = self.get_mut(id) else { return };
            if s.rdp.is_none() || s.state == SessState::Closed {
                return;
            }
            if let Err(e) = fullscreen_session(s, host) {
                self.queued.push(SessEvent::Error(id, e));
            }
        }
        #[cfg(not(windows))]
        let _ = id;
    }

    /// Steht die Sitzung gerade im eigenen Vollbild?
    pub fn is_fullscreen(&self, id: u64) -> bool {
        #[cfg(windows)]
        {
            self.get(id).and_then(|s| s.window.as_ref()).is_some_and(|w| w.is_fullscreen())
        }
        #[cfg(not(windows))]
        {
            let _ = id;
            false
        }
    }

    /// Gelöste RDP-Sitzung zurück in den Tab: Steuerelement ins Hauptfenster, Fenster zu. Der
    /// nächste `tick` meldet `Redocked`, damit die App den Tab wählt.
    pub fn redock(&mut self, id: u64) {
        let host = self.host;
        if let Some(s) = self.get_mut(id) {
            if redock_session(s, host) {
                self.queued.push(SessEvent::Redocked { id, from_window: false });
            }
        }
    }

    /// Läuft die Sitzung in einem eigenen Fenster (RDP über das Steuerelement)?
    pub fn is_detached(&self, id: u64) -> bool {
        #[cfg(windows)]
        {
            self.get(id).is_some_and(|s| s.window.is_some())
        }
        #[cfg(not(windows))]
        {
            let _ = id;
            false
        }
    }

    /// Eigenes Fenster der Sitzung nach vorn holen.
    pub fn bring_to_front(&self, id: u64) {
        let Some(s) = self.get(id) else { return };
        #[cfg(windows)]
        if let Some(w) = &s.window {
            w.to_front();
            return;
        }
        if !s.embed {
            if let Some(h) = s.hwnd {
                winutil::bring_to_front(h);
            }
        }
    }

    /// Einmal je Frame: Fenster suchen, einbetten, Position setzen, Ende erkennen.
    /// `host` = HWND des Hauptfensters, `rect` = Tabfläche in physischen Pixeln,
    /// `visible_id` = Session im aktiven Tab (andere werden versteckt), `blocked` = Dialog offen
    /// (verdeckt nur Sitzungen im Tab), `locked` = Remoteject gesperrt (blendet auch die eigenen
    /// Fenster aus).
    pub fn tick(&mut self, host: Option<Hwnd>, rect: Option<(i32, i32, i32, i32)>, visible_id: Option<u64>, blocked: bool, locked: bool) -> Vec<SessEvent> {
        let mut ev = std::mem::take(&mut self.queued);
        let now = Instant::now();
        let blocked = blocked || locked;
        if host.is_some() {
            self.host = host;
        }
        // Ziel beim Zurückholen aus dem Systemmenü: ohne `host` das zuletzt bekannte Hauptfenster,
        // sonst bliebe die Sitzung im Fenster und der Wunsch ginge still verloren
        #[cfg(windows)]
        let dock_host = host.or(self.host);
        #[cfg(windows)]
        crate::web::reap();
        #[cfg(windows)]
        let mut any_fullscreen = false;
        for s in self.list.iter_mut() {
            if s.state == SessState::Closed {
                continue;
            }
            let show = visible_id == Some(s.id) && !blocked;
            #[cfg(windows)]
            if s.rdp.is_some() {
                // Ereignisse des eigenen Fensters
                let mut activated = false;
                for e in s.window.as_ref().map(|w| w.take_events()).unwrap_or_default() {
                    match e {
                        // X oder Alt+F4: trennen wie im Tab, ohne Rückfrage
                        crate::rdp_window::WinEvent::Close => close_session(s),
                        crate::rdp_window::WinEvent::Redock => {
                            if redock_session(s, dock_host) {
                                ev.push(SessEvent::Redocked { id: s.id, from_window: true });
                            }
                        }
                        crate::rdp_window::WinEvent::Activated => activated = true,
                        // das Innenmaß wird unten jedes Mal neu gelesen
                        crate::rdp_window::WinEvent::Resized => {}
                        // Maximieren im Fenster einer Sitzung mit Art "Vollbild": Vollbild auf dem
                        // Monitor des Fensters
                        crate::rdp_window::WinEvent::Maximize => {
                            s.fs_from.get_or_insert(FsFrom::Window);
                            go_fullscreen(s, 0);
                        }
                        crate::rdp_window::WinEvent::LeaveFullscreen => {
                            if exit_fullscreen(s, dock_host) {
                                ev.push(SessEvent::Redocked { id: s.id, from_window: true });
                            }
                        }
                        // Leiste weggezogen: Vollbild aus, Fenster an der Maus; losgelassen wieder
                        // Vollbild, die Herkunft bleibt
                        crate::rdp_window::WinEvent::Detach { x, y } => {
                            leave_fullscreen_window(s, true);
                            if let Some(w) = s.window.as_ref() {
                                w.start_detach(x, y);
                            }
                        }
                        crate::rdp_window::WinEvent::Dropped => {
                            if s.fs_from.is_some() {
                                go_fullscreen(s, 0);
                            }
                        }
                    }
                }
                if s.window.as_ref().is_some_and(|w| w.finish_detach_if_released()) && s.fs_from.is_some() {
                    go_fullscreen(s, 0);
                }
                // Strg+Alt+Pause: das Steuerelement wünscht Vollbild an oder aus (eigenes Setzen von
                // `FullScreen` meldet es ebenso, das passt dann schon)
                if let Some(go) = s.rdp.as_mut().and_then(|r| r.take_fullscreen_request()) {
                    let is_fs = s.window.as_ref().is_some_and(|w| w.is_fullscreen());
                    if go && !is_fs {
                        if let Err(e) = fullscreen_session(s, dock_host) {
                            ev.push(SessEvent::Error(s.id, e));
                        }
                    } else if !go && is_fs && exit_fullscreen(s, dock_host) {
                        ev.push(SessEvent::Redocked { id: s.id, from_window: true });
                    }
                }
                any_fullscreen |= s.window.as_ref().is_some_and(|w| w.is_fullscreen());
                let mut failed = None;
                if let Some(w) = s.window.as_ref() {
                    // im eigenen Fenster: füllt dessen Innenfläche, nur Sperren blendet es aus
                    let shown = !locked;
                    let cr = w.client_rect();
                    if let Some(rdp) = s.rdp.as_mut() {
                        match rdp.ensure(w.hwnd(), cr) {
                            Ok(_) => {
                                s.hwnd = Some(rdp.hwnd()).filter(|h| *h != 0);
                                // minimiert ist die Innenfläche leer, dann bleibt alles, wie es ist
                                if cr.2 > 0 && cr.3 > 0 {
                                    rdp.place(cr, shown);
                                }
                                if activated {
                                    rdp.focus();
                                }
                            }
                            Err(e) => failed = Some(e),
                        }
                    }
                    if s.window_shown != shown {
                        s.window_shown = shown;
                        // Gesperrt im Vollbild: beim Entsperren nach vorn holen, sonst läge die
                        // Taskleiste über dem randlosen Fenster und Tasten gingen ins Hauptfenster
                        if !shown && w.is_fullscreen() {
                            s.window_front = true;
                        }
                        let offline = s.rdp.as_ref().is_some_and(|r| r.is_offline());
                        show_window(w, shown, shown && std::mem::take(&mut s.window_front), offline);
                    }
                } else if let (Some(rdp), Some(h), Some(r)) = (s.rdp.as_mut(), host, rect.or(s.last_rect)) {
                    // Ohne Sitzungsfläche (eine Ansicht wie die Übersicht ist aktiv) die zuletzt
                    // bekannte: ausblenden muss es die Sitzung trotzdem, sonst läge ihr Bild über der Ansicht
                    match rdp.ensure(h, r) {
                        Ok(_) => {
                            s.hwnd = Some(rdp.hwnd()).filter(|h| *h != 0);
                            s.last_rect = Some(r);
                            rdp.place(r, show);
                            rdp.set_holes(if show { crate::rdp_ax::holes_in(r, &self.cut) } else { Vec::new() });
                            rdp.set_input(!self.input_locked);
                            if show && std::mem::take(&mut s.focus_pending) {
                                rdp.focus();
                            }
                        }
                        Err(e) => failed = Some(e),
                    }
                }
                if let Some(e) = failed {
                    rdp_failed(s, &mut ev, e);
                    continue;
                }
                // "Minimieren" der Verbindungsleiste gilt dem Fenster, in dem das Steuerelement hängt
                let frame = s.window.as_ref().map(|w| w.hwnd()).or(host).unwrap_or(0);
                let Some(rdp) = s.rdp.as_mut() else { continue };
                let state = rdp.poll(frame);
                if rdp.take_keys_error() {
                    ev.push(SessEvent::Error(s.id, t("Die Sitzung hat die gesendeten Tasten nicht angenommen.", "The session did not accept the keys that were sent.").into()));
                }
                match state {
                    crate::rdp_ax::AxState::Connected => {
                        s.state = SessState::Connected;
                        s.connected_at = Some(now);
                        ev.push(SessEvent::Connected(s.id));
                    }
                    crate::rdp_ax::AxState::Closed(err) => {
                        s.no_retry = s.rdp.as_ref().is_some_and(|r| r.no_retry());
                        let secs = s.connected_at.map(|t| t.elapsed().as_secs() as i64).unwrap_or(0);
                        if let Some(e) = err {
                            s.error = Some(e.clone());
                            ev.push(SessEvent::Error(s.id, e));
                        }
                        // erst das Steuerelement, dann das Fenster, in dem es hängt
                        s.rdp = None;
                        s.window = None;
                        s.hwnd = None;
                        s.state = SessState::Closed;
                        ev.push(SessEvent::Closed { id: s.id, conn_id: s.spec.conn_id.clone(), seconds: secs, user_closed: s.user_closed });
                    }
                    _ => {}
                }
                continue;
            }
            #[cfg(windows)]
            if let Some(web) = s.web.as_mut() {
                if let (Some(h), Some(r)) = (host, rect.or(s.last_rect)) {
                    s.last_rect = Some(r);
                    match web.ensure(h, &s.spec) {
                        Ok(first) => {
                            if let Some((warn, text)) = web.take_note().map(|n| n.message()) {
                                ev.push(SessEvent::Status(s.id, warn, text));
                            }
                            if first {
                                s.state = SessState::Connected;
                                s.connected_at = Some(now);
                                ev.push(SessEvent::Connected(s.id));
                            }
                        }
                        Err(e) => {
                            s.error = Some(e.clone());
                            ev.push(SessEvent::Error(s.id, e));
                            s.web = None;
                            s.state = SessState::Closed;
                            ev.push(SessEvent::Closed { id: s.id, conn_id: s.spec.conn_id.clone(), seconds: 0, user_closed: s.user_closed });
                            continue;
                        }
                    }
                    show_pane(&mut web.pane, r, show, &self.cut, self.input_locked, &mut s.focus_pending);
                }
                continue;
            }
            #[cfg(windows)]
            if let Some(tt) = s.term.as_mut() {
                if let Some(r) = rect {
                    s.last_rect = Some(r);
                }
                // Gezeichnet wird in `mainui`, hier nur der Tastaturfokus beim Aktivieren des Tabs
                if show && std::mem::take(&mut s.focus_pending) {
                    tt.want_focus();
                }
                let steps = tt.poll();
                if let Some(why) = tt.take_transcript_error() {
                    ev.push(SessEvent::Notice(s.id, why));
                }
                for step in steps {
                    match step {
                        crate::term::tab::TermStep::Connected => {
                            s.state = SessState::Connected;
                            s.connected_at = Some(now);
                            ev.push(SessEvent::Connected(s.id));
                        }
                        crate::term::tab::TermStep::Ended { clean: _, text } => {
                            if let Some(e) = text {
                                s.error = Some(e.clone());
                                ev.push(SessEvent::Error(s.id, e));
                            }
                            s.state = SessState::Closed;
                            let secs = s.connected_at.map(|t| t.elapsed().as_secs() as i64).unwrap_or(0);
                            ev.push(SessEvent::Closed { id: s.id, conn_id: s.spec.conn_id.clone(), seconds: secs, user_closed: s.user_closed });
                        }
                    }
                }
                continue;
            }
            #[cfg(windows)]
            if let Some(x) = s.transfer.as_mut() {
                if let Some(r) = rect {
                    s.last_rect = Some(r);
                }
                s.focus_pending = false;
                for step in x.poll() {
                    match step {
                        crate::transfer::Step::Connected => {
                            s.state = SessState::Connected;
                            s.connected_at = Some(now);
                            ev.push(SessEvent::Connected(s.id));
                        }
                        crate::transfer::Step::Ended { text } => {
                            if let Some(e) = text {
                                s.error = Some(e.clone());
                                ev.push(SessEvent::Error(s.id, e));
                            }
                            s.state = SessState::Closed;
                            let secs = s.connected_at.map(|t| t.elapsed().as_secs() as i64).unwrap_or(0);
                            ev.push(SessEvent::Closed { id: s.id, conn_id: s.spec.conn_id.clone(), seconds: secs, user_closed: s.user_closed });
                        }
                    }
                }
                continue;
            }
            #[cfg(windows)]
            if let Some(v) = s.vnc.as_mut() {
                let mut steps = Vec::new();
                let shown = show && v.connected();
                if let (Some(h), Some(r)) = (host, rect.or(s.last_rect)) {
                    s.last_rect = Some(r);
                    match v.ensure(h) {
                        Ok(()) => show_pane(&mut v.pane, r, shown, &self.cut, self.input_locked, &mut s.focus_pending),
                        Err(e) => steps.push(crate::vnc::Step::Closed(Some(crate::vnc::Fault::last(e)))),
                    }
                }
                steps.extend(v.poll());
                v.sync_clipboard(show && !self.input_locked);
                for step in steps {
                    match step {
                        crate::vnc::Step::Connected => {
                            s.state = SessState::Connected;
                            s.connected_at.get_or_insert(now);
                            ev.push(SessEvent::Connected(s.id));
                        }
                        crate::vnc::Step::Closed(err) => {
                            if let Some(e) = err {
                                s.error = Some(e.text.clone());
                                s.no_retry = !e.retry;
                                ev.push(SessEvent::Error(s.id, e.text));
                            }
                            s.vnc = None;
                            s.state = SessState::Closed;
                            let secs = s.connected_at.map(|t| t.elapsed().as_secs() as i64).unwrap_or(0);
                            ev.push(SessEvent::Closed { id: s.id, conn_id: s.spec.conn_id.clone(), seconds: secs, user_closed: s.user_closed });
                            break;
                        }
                    }
                }
                continue;
            }
            // Prozess beendet?
            let alive = s.pid != 0 && winutil::process_alive(s.pid);
            let window_alive = s.hwnd.map(winutil::is_window).unwrap_or(false);
            // Ohne Prozess (`close_session`, geschlossener Web-Tab) endet die Sitzung mit dem Schließen
            let ended = if s.pid == 0 { s.user_closed } else { !alive && s.started.elapsed() > Duration::from_millis(800) };
            if ended && !window_alive {
                // mstsc startet je nach Version einen Folgeprozess; Fenster der Klasse dann über alle Prozesse suchen
                s.state = SessState::Closed;
                let secs = s.connected_at.map(|t| t.elapsed().as_secs() as i64).unwrap_or(0);
                for f in &s.temp_files {
                    let _ = std::fs::remove_file(f);
                }
                if let Some(h) = &s.cred_host {
                    winutil::cred_delete_termsrv(h);
                }
                if let Some(pp) = s.putty_profile.take() {
                    crate::proto_other::remove_putty_profile(&pp);
                }
                ev.push(SessEvent::Closed { id: s.id, conn_id: s.spec.conn_id.clone(), seconds: secs, user_closed: s.user_closed });
                continue;
            }
            if s.hwnd.is_some() && !window_alive {
                s.hwnd = None;
            }
            // Fenster suchen
            if s.hwnd.is_none() && s.started.elapsed() >= s.min_wait {
                if let Some(h) = winutil::main_window_of(s.pid) {
                    let title = winutil::window_title(h);
                    let class_ok = s.window_class.map(|c| winutil::window_class(h) == c).unwrap_or(true) && !s.skip_titles.iter().any(|t| title.contains(t));
                    if class_ok {
                        s.hwnd = Some(h);
                        if s.embed {
                            if let Some(host) = host {
                                // PuTTY holte sich sonst bei jeder Größenänderung Titel und Rahmen zurück
                                let zoomed = s.window_class == Some("PuTTY");
                                winutil::embed(h, host, zoomed);
                                // Ausgeblendet verliert es den Fokus, den es seit dem Start hatte: zurück,
                                // sobald es im Tab wieder steht
                                if zoomed {
                                    s.focus_pending = true;
                                }
                            }
                        }
                        if s.state == SessState::Starting {
                            s.state = SessState::Connected;
                            s.connected_at = Some(now);
                            ev.push(SessEvent::Connected(s.id));
                        }
                    }
                } else if s.started.elapsed() > s.max_wait && s.state == SessState::Starting {
                    // nicht einzufangen: läuft als eigenes Fenster weiter
                    s.embed = false;
                    s.state = SessState::Connected;
                    s.connected_at = Some(now);
                    ev.push(SessEvent::Connected(s.id));
                }
            }
            if s.embed {
                if let (Some(h), Some(r)) = (s.hwnd, rect.or(s.last_rect)) {
                    // Programmfenster lassen sich nicht zuschneiden: unter einem Menü ausblenden
                    let show = show && crate::rdp_ax::holes_in(r, &self.cut).is_empty();
                    let target = if show { r } else { (r.0, r.1, r.2, r.3) };
                    if s.last_rect != Some(target) || show != winutil_visible(h) {
                        winutil::place(h, target.0, target.1, target.2, target.3, show);
                        s.last_rect = Some(target);
                    }
                    if show && std::mem::take(&mut s.focus_pending) {
                        winutil::focus(h);
                    }
                }
            }
        }
        // Die Leiste des Steuerelements kommt im Vollbild trotz `DisplayConnectionBar = false`,
        // einmal je Wechsel ins Vollbild; die eigene (`fs_bar`) ersetzt sie
        #[cfg(windows)]
        if any_fullscreen {
            let n = crate::rdp_window::hide_control_bars();
            if n > 0 {
                crate::rdp_ax::debug(&format!("Leiste des Steuerelements ausgeblendet ({n})"));
            }
        }
        ev
    }

    pub fn remove(&mut self, id: u64) {
        self.list.retain(|s| s.id != id);
    }

    pub fn active_count(&self) -> usize {
        self.list.iter().filter(|s| s.state != SessState::Closed).count()
    }

    /// Bild des Sitzungsfensters (für die Übersicht).
    pub fn capture(&self, id: u64) -> Option<(u32, u32, Vec<u8>)> {
        let s = self.get(id)?;
        winutil::capture(s.hwnd?)
    }

    /// Wie `capture`, auch für Webseiten und VNC: deren Ansicht liegt in einem eigenen Trägerfenster.
    /// Das eingebaute Terminal zeichnet egui ins Hauptfenster: dessen Bild, auf die Fläche des Tabs
    /// zugeschnitten. Nur für die Sitzung im Vordergrund, eine verborgene Ansicht zeichnet nichts.
    pub fn capture_shown(&self, id: u64) -> Option<(u32, u32, Vec<u8>)> {
        #[cfg(windows)]
        {
            let s = self.get(id)?;
            if s.term.is_some() || s.transfer.is_some() {
                let (w, h, px) = winutil::capture(self.host?)?;
                return crop(w, h, &px, s.last_rect?);
            }
            if let Some(pane) = s.web.as_ref().map(|w| &w.pane).or(s.vnc.as_ref().map(|v| &v.pane)) {
                // VNC ohne Verbindung ist noch verborgen und gäbe ein leeres Bild
                return pane.container().filter(|_| s.has_view()).and_then(winutil::capture);
            }
        }
        self.capture(id)
    }

    pub fn shutdown(&mut self) {
        let ids: Vec<u64> = self.list.iter().map(|s| s.id).collect();
        for id in ids {
            self.close(id);
        }
        // "Cache löschen nach dem Schließen" auch beim Beenden abwarten
        #[cfg(windows)]
        crate::web::finish_retiring(Duration::from_secs(3));
        // Mitschriften des Terminals: ssh ist beendet, der Rest der Ausgabe wird noch geschrieben
        #[cfg(windows)]
        {
            let until = Instant::now() + Duration::from_secs(2);
            while Instant::now() < until && self.list.iter().any(|s| s.term.as_ref().is_some_and(|t| !t.finished())) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        for s in &self.list {
            for f in &s.temp_files {
                let _ = std::fs::remove_file(f);
            }
            if let Some(h) = &s.cred_host {
                winutil::cred_delete_termsrv(h);
            }
            if let Some(pp) = &s.putty_profile {
                crate::proto_other::remove_putty_profile(pp);
            }
        }
        // In den Explorer gezogene Dateien vom Server
        #[cfg(windows)]
        if self.list.iter().any(|s| s.transfer.is_some()) {
            let _ = std::fs::remove_dir_all(crate::transfer::drag::own_dir());
        }
    }
}

/// Ausschnitt `r` (x, y, Breite, Höhe) eines RGBA-Bildes der Größe `w` x `h`, am Rand beschnitten.
/// `None`, wenn nichts davon im Bild liegt.
fn crop(w: u32, h: u32, px: &[u8], r: (i32, i32, i32, i32)) -> Option<(u32, u32, Vec<u8>)> {
    let x0 = r.0.clamp(0, w as i32) as usize;
    let y0 = r.1.clamp(0, h as i32) as usize;
    let x1 = (r.0.saturating_add(r.2)).clamp(0, w as i32) as usize;
    let y1 = (r.1.saturating_add(r.3)).clamp(0, h as i32) as usize;
    if x1 <= x0 || y1 <= y0 || px.len() < (w * h * 4) as usize {
        return None;
    }
    let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
    for y in y0..y1 {
        let row = y * w as usize * 4;
        out.extend_from_slice(&px[row + x0 * 4..row + x1 * 4]);
    }
    Some(((x1 - x0) as u32, (y1 - y0) as u32, out))
}

fn winutil_visible(h: Hwnd) -> bool {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(h as _) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = h;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Datenordner des Tests (darin der Temp-Ordner des Programms). Die Sperre gilt, solange der
    /// Test sie hält: `REMOTEJECT_DATA` gilt für den ganzen Prozess.
    fn data_dir() -> (std::sync::MutexGuard<'static, ()>, PathBuf) {
        let g = winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let name = std::thread::current().name().unwrap_or("test").rsplit("::").next().unwrap_or("test").to_string();
        let dir = std::env::temp_dir().join(format!("rdpm-session-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &dir);
        (g, dir)
    }

    fn spec(settings: ProtoSettings, may_reveal: bool) -> LaunchSpec {
        LaunchSpec {
            conn_id: "c1".into(),
            name: "Server".into(),
            host: "srv1".into(),
            protocol: Protocol::Rdp,
            settings,
            username: "root".into(),
            password: "geheim-123".into(),
            domain: String::new(),
            cred_extra: CredentialExtra::default(),
            tab_size: (800, 600),
            rdp_cfg: RdpConfig::default(),
            vnc_cfg: VncConfig::default(),
            putty_cfg: PuttyConfig::default(),
            hyperv_vm: None,
            mac: String::new(),
            description: String::new(),
            extra: Vec::new(),
            conn_extra: Vec::new(),
            has_cred: true,
            may_reveal,
            start_dir: String::new(),
        }
    }

    /// PuTTY mit festem Profil (`-load`, legt kein Profil in der Registry an), putty.exe als leere
    /// Datei im Testordner; die Version kommt aus `test_hook::PUTTY_VERSION`.
    fn putty_spec(dir: &std::path::Path, may_reveal: bool) -> LaunchSpec {
        let exe = dir.join("putty.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        let p = PuttySettings { profile: "rdpm-test".into(), ..Default::default() };
        let mut s = spec(ProtoSettings::Putty(p), may_reveal);
        s.protocol = Protocol::Putty;
        s.putty_cfg.putty_path = exe.display().to_string();
        s
    }

    fn vnc_spec(dir: &std::path::Path, app: VncApp, may_reveal: bool) -> LaunchSpec {
        let exe = dir.join("vncviewer.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        let v = VncSettings { builtin: false, app, ..Default::default() };
        let mut s = spec(ProtoSettings::Vnc(v), may_reveal);
        s.protocol = Protocol::Vnc;
        s.vnc_cfg.tightvnc_path = exe.display().to_string();
        s.vnc_cfg.ultravnc_path = exe.display().to_string();
        s
    }

    fn set_putty(v: Option<(u16, u16, u16, u16)>) {
        test_hook::PUTTY_VERSION.with(|c| c.set(v));
    }

    fn remove(l: &Launch) {
        for f in l.secret_files.iter().chain(&l.temp_files) {
            let _ = std::fs::remove_file(f);
        }
    }

    /// Argumente, in die Windows selbst eine Befehlszeile zerlegt.
    fn argv(line: &str) -> Vec<String> {
        use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
        let line: Vec<u16> = format!("p.exe {line}").encode_utf16().chain([0]).collect();
        let mut n = 0;
        // SAFETY: nullterminierte Zeile; die Zeiger gelten, bis der Prozess endet (nicht freigegeben)
        unsafe {
            let v = CommandLineToArgvW(line.as_ptr(), &mut n);
            (1..n as usize)
                .map(|i| {
                    let p = *v.add(i);
                    let len = (0..).take_while(|&k| *p.add(k) != 0).count();
                    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
                })
                .collect()
        }
    }

    /// Windows selbst zerlegt die Befehlszeile wieder in genau dieses eine Argument.
    #[cfg(windows)]
    #[test]
    fn quote_is_one_argument() {
        for s in ["srv1", "", "a b", r"a b\", r#"x\" -proxycmd calc "#, r#"a"b"#, r"C:\Ordner\", "a\tb", r#"\\" "#] {
            assert_eq!(argv(&format!("{} ende", quote(s))), [s, "ende"], "{}", quote(s));
        }
    }

    /// Kommt keine Sitzung zustande, bleibt der entpackte SSH-Schlüssel nicht liegen.
    #[cfg(windows)]
    #[test]
    fn failed_start_leaves_no_key_file() {
        let (_g, dir) = data_dir();
        let mut s = putty_spec(&dir, true);
        set_putty(Some((0, 77, 0, 0)));
        let key = "AUDIT-SCHLUESSEL";
        s.cred_extra.ssh_key_embedded = true;
        s.cred_extra.ssh_key_data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, key);
        let left = || std::fs::read_dir(winutil::temp_dir()).unwrap().flatten().filter(|e| std::fs::read(e.path()).is_ok_and(|b| b == key.as_bytes())).count();
        test_hook::FAIL_START.with(|f| f.set(true));
        let r = Sessions::default().start(s.clone(), false);
        test_hook::FAIL_START.with(|f| f.set(false));
        assert!(r.is_err());
        assert_eq!(left(), 0);
        // Gegenprobe: beim gelungenen Start liegt er da, bis die Sitzung zu ist
        let l = plan(&s).unwrap();
        assert_eq!(left(), 1);
        remove(&l);
    }

    /// Leser-Sperre: Das Kennwort steht für Leser nie in der Befehlszeile. PuTTY bekommt es ab
    /// 0.77 für alle Rollen über `-pwfile`; ältere PuTTY: Leser bekommen eine Meldung statt einer
    /// Befehlszeile, Administratoren und Bearbeiter wie bisher `-pw`. VNC: für Leser in der
    /// Optionsdatei des Viewers (VNC-Format), Administratoren wie bisher.
    #[test]
    fn reader_never_gets_password_on_command_line() {
        let (_g, dir) = data_dir();
        for old in [Some((0, 76, 0, 0)), None] {
            set_putty(old);
            assert_eq!(plan(&putty_spec(&dir, false)).err().as_deref(), Some(putty_too_old()), "Leser, PuTTY {old:?}");
            let l = plan(&putty_spec(&dir, true)).expect("Administrator wie bisher");
            assert!(l.args.contains("-pw geheim-123") && l.secret_files.is_empty(), "{}", l.args);
        }
        set_putty(Some((0, 77, 0, 0)));
        for may_reveal in [false, true] {
            let l = plan(&putty_spec(&dir, may_reveal)).expect("PuTTY 0.77");
            assert!(!l.args.contains("geheim-123"), "{}", l.args);
            assert_eq!(l.secret_files.len(), 1);
            let f = &l.secret_files[0];
            assert!(f.starts_with(winutil::temp_dir()), "{f:?}");
            assert!(l.args.contains(&format!("-pwfile {}", quote(&f.display().to_string()))), "{}", l.args);
            assert_eq!(std::fs::read_to_string(f).unwrap(), "geheim-123");
            remove(&l);
        }
        // Eigene Befehlszeile mit -pw: Leser nicht, Administrator wie bisher
        set_putty(Some((0, 77, 0, 0)));
        for (cmd, refused) in [("-ssh root@srv1 -pw geheim-123", true), ("-ssh root@srv1 -pwfile C:\\pw.txt", false), ("-ssh root@srv1", false)] {
            let mut s = putty_spec(&dir, false);
            s.password.clear();
            if let ProtoSettings::Putty(p) = &mut s.settings {
                p.own_cmdline = true;
                p.cmdline = cmd.into();
            }
            assert_eq!(plan(&s).is_err(), refused, "{cmd}");
            s.may_reveal = true;
            assert!(plan(&s).is_ok(), "Administrator: {cmd}");
        }
        // Scheitert die Kennwortdatei, bleibt kein entschlüsselter Schlüssel im Temp-Ordner liegen
        let mut s = putty_spec(&dir, true);
        s.cred_extra.ssh_key_embedded = true;
        s.cred_extra.ssh_key_data = crate::app::base64_encode(b"schluessel");
        s.cred_extra.ssh_key_ext = ".ppk".into();
        // Schlüsseldateien im Temp-Ordner; den können andere Tests mitbenutzen, also nur die neuen zählen
        let ppk = || -> std::collections::HashSet<PathBuf> {
            std::fs::read_dir(winutil::temp_dir()).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "ppk")).collect()
        };
        let before = ppk();
        let l = plan(&s).expect("Gegenprobe: Schlüssel kommt in den Temp-Ordner");
        assert!(l.temp_files.iter().any(|f| !before.contains(f) && f.is_file()), "Gegenprobe: {:?}", l.temp_files);
        remove(&l);
        let before = ppk();
        test_hook::FAIL_SECRET.with(|f| f.set(true));
        let r = plan(&s);
        test_hook::FAIL_SECRET.with(|f| f.set(false));
        assert!(r.is_err(), "Kennwortdatei nicht anlegbar");
        let left: Vec<_> = ppk().difference(&before).cloned().collect();
        assert!(left.is_empty(), "Schlüsseldatei wieder weg: {left:?}");
        // Ohne Kennwort braucht auch ein Leser kein neues PuTTY
        set_putty(Some((0, 76, 0, 0)));
        let mut s = putty_spec(&dir, false);
        s.password.clear();
        assert!(plan(&s).is_ok());

        let hex = crate::proto_other::vnc_password_hex("geheim-123");
        assert_eq!(hex, "fc0d16ad7bbd8ec0");
        for app in [VncApp::TightVnc, VncApp::UltraVnc] {
            let l = plan(&vnc_spec(&dir, app, false)).expect("Leser, VNC");
            assert!(!l.args.contains("geheim"), "{app:?}: {}", l.args);
            assert_eq!(l.secret_files.len(), 1, "{app:?}");
            let text = std::fs::read_to_string(&l.secret_files[0]).unwrap();
            assert!(text.contains(&format!("\r\npassword={hex}\r\n")) && text.contains("\r\nport=5900\r\n"), "{text}");
            let file = l.secret_files[0].display().to_string();
            match app {
                VncApp::TightVnc => assert_eq!(l.args, format!("srv1 -optionsfile=\"{file}\"")),
                // Mit Ziel in der Befehlszeile liest UltraVNC die Datei nicht (m_connectionSpecified)
                VncApp::UltraVnc => assert_eq!(l.args, format!("-config \"{file}\" -nostatus")),
            }
            remove(&l);
            let l = plan(&vnc_spec(&dir, app, true)).expect("Administrator, VNC");
            assert!(l.args.contains("-password") && l.args.contains("geheim-123") && l.secret_files.is_empty(), "{app:?}: {}", l.args);
            assert!(!std::fs::read_to_string(&l.temp_files[0]).unwrap().contains("password="));
            remove(&l);
        }
        // Eigene Optionsdatei: dort kommt das Kennwort nicht hinein, Leser bekommen eine Meldung
        let own = dir.join("eigen.vnc");
        std::fs::write(&own, "[connection]\r\nhost=srv1\r\n").unwrap();
        let mut s = vnc_spec(&dir, VncApp::UltraVnc, false);
        if let ProtoSettings::Vnc(v) = &mut s.settings {
            v.use_own_file = true;
            v.own_file = own.display().to_string();
        }
        assert!(plan(&s).is_err());
        s.may_reveal = true;
        assert!(plan(&s).is_ok());
        // Externe Anwendung als Verbindung mit %password%: Leser nicht
        let e = ExtAppSettings { program: "tool.exe".into(), params: "-u %username% -p %password%".into(), ..Default::default() };
        let mut s = spec(ProtoSettings::ExtApp(e), false);
        s.protocol = Protocol::ExtApp;
        assert!(plan(&s).err().is_some_and(|m| !m.contains("geheim")));
        s.may_reveal = true;
        assert_eq!(plan(&s).unwrap().args, "-u root -p geheim-123");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Die Kennwortdatei gibt es beim Start des Programms, danach nicht mehr.
    #[test]
    fn pwfile_is_removed_after_start() {
        let (_g, dir) = data_dir();
        test_hook::LAUNCHED.with(|v| v.borrow_mut().clear());
        set_putty(Some((0, 77, 0, 0)));
        let mut sessions = Sessions::default();
        sessions.start(putty_spec(&dir, false), false).expect("Start");
        sessions.start(vnc_spec(&dir, VncApp::UltraVnc, false), false).expect("Start VNC");
        let launched = test_hook::LAUNCHED.with(|v| v.borrow().clone());
        assert_eq!(launched.len(), 2);
        for (exe, args, files) in &launched {
            assert_eq!(files.len(), 1, "{exe} {args}");
            let (f, existed) = &files[0];
            assert!(existed, "beim Start da: {f:?}");
            assert!(!f.exists(), "nach dem Start weg: {f:?}");
            assert!(!args.contains("geheim"), "{args}");
        }
        // Scheitert der Start, sind die Dateien trotzdem weg
        test_hook::LAUNCHED.with(|v| v.borrow_mut().clear());
        test_hook::FAIL_START.with(|f| f.set(true));
        let r = sessions.start(putty_spec(&dir, false), false);
        test_hook::FAIL_START.with(|f| f.set(false));
        assert!(r.is_err());
        let launched = test_hook::LAUNCHED.with(|v| v.borrow().clone());
        let (f, existed) = &launched[0].2[0];
        assert!(*existed && !f.exists(), "nach gescheitertem Start weg: {f:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // RDP im eigenen Fenster. Im Test entsteht kein Steuerelement und keine Verbindung
    // (`RdpAx::ensure`), die Fenster bleiben unsichtbar: `show_window` zeigt im Test nie etwas,
    // geprüft wird der gewünschte Zustand `window_shown` und dass Windows das Fenster nie zeigt.

    fn rdp_spec(display: RdpDisplay) -> LaunchSpec {
        let r = RdpSettings { display, resolution: "640x480".into(), ..Default::default() };
        spec(ProtoSettings::Rdp(r), true)
    }

    #[cfg(windows)]
    fn window_hwnd(ss: &Sessions, id: u64) -> Hwnd {
        ss.get(id).and_then(|s| s.window.as_ref()).map(|w| w.hwnd()).expect("Fenster")
    }

    /// Unsichtbares Fenster als Hauptfenster der Tests
    #[cfg(windows)]
    fn fake_main() -> crate::rdp_window::RdpWindow {
        crate::rdp_window::RdpWindow::create("Hauptfenster", (800, 600), 0, false, false).expect("Hauptfenster")
    }

    #[cfg(windows)]
    fn has_event(ev: &[SessEvent], f: impl Fn(&SessEvent) -> bool) -> bool {
        ev.iter().any(f)
    }

    #[test]
    fn window_mode_uses_activex() {
        let base = RdpSettings { display: RdpDisplay::Window, ..Default::default() };
        assert!(crate::rdp_ax::uses_activex(&base));
        let mstsc: [fn(&mut RdpSettings); 6] = [
            |s| s.display = RdpDisplay::WindowMstsc,
            |s| s.remoteapp = true,
            |s| s.display = RdpDisplay::FullscreenMulti,
            |s| s.usb_devices = true,
            |s| s.cameras = true,
            |s| s.display = RdpDisplay::FullscreenAll,
        ];
        for (i, f) in mstsc.iter().enumerate() {
            let mut s = base.clone();
            f(&mut s);
            assert!(!crate::rdp_ax::uses_activex(&s), "Fall {i} bleibt bei mstsc");
        }
        // Modus Fenster startet kein Programm, die Sitzung beginnt gleich im eigenen Fenster
        #[cfg(windows)]
        {
            test_hook::LAUNCHED.with(|v| v.borrow_mut().clear());
            let mut ss = Sessions::default();
            let id = ss.start(rdp_spec(RdpDisplay::Window), false).expect("Start");
            assert!(test_hook::LAUNCHED.with(|v| v.borrow().is_empty()), "kein mstsc");
            assert!(ss.is_detached(id));
            let s = ss.get(id).unwrap();
            assert!(!s.embed);
            assert_eq!(s.window.as_ref().unwrap().client_rect(), (0, 0, 640, 480));
            assert!(!winutil_visible(window_hwnd(&ss, id)));
        }
    }

    /// Während eines Dialogs (`set_input_locked`) bleibt die Sitzung im Tab sichtbar, ihr Fenster
    /// nimmt aber keine Eingaben an; danach wieder.
    #[cfg(windows)]
    #[test]
    fn input_lock_disables_embedded_session() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let tab = (10, 20, 640, 480);
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Tab), false).expect("Start");
        let input = |ss: &Sessions| ss.get(id).unwrap().rdp.as_ref().unwrap().input_wanted;
        ss.tick(host, Some(tab), Some(id), false, false);
        assert_eq!(input(&ss), Some(true), "ohne Dialog bedienbar");
        ss.set_input_locked(true);
        ss.tick(host, Some(tab), Some(id), false, false);
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((10, 20, 640, 480, true)), "sichtbar");
        assert_eq!(input(&ss), Some(false), "Dialog offen: gesperrt");
        ss.set_input_locked(false);
        ss.tick(host, Some(tab), Some(id), false, false);
        assert_eq!(input(&ss), Some(true), "Dialog zu: wieder bedienbar");
    }

    /// Eine Ansicht (Übersicht, Logbuch) im aktiven Tab hat keine Sitzungsfläche: die eingebettete
    /// Sitzung muss trotzdem ausgeblendet werden, sonst liegt ihr Bild über der Ansicht.
    #[cfg(windows)]
    #[test]
    fn view_tab_hides_embedded_session() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let tab = (10, 20, 640, 480);
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Tab), false).expect("Start");
        ss.tick(host, Some(tab), Some(id), false, false);
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((10, 20, 640, 480, true)), "im Tab sichtbar");
        ss.tick(host, None, None, false, false);
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((10, 20, 640, 480, false)), "Ansicht aktiv: ausgeblendet");
    }

    #[cfg(windows)]
    #[test]
    fn undock_and_redock_move_window() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let tab = (10, 20, 640, 480);
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Tab), false).expect("Start");
        assert!(!ss.is_detached(id));
        ss.tick(host, Some(tab), Some(id), false, false);
        assert_eq!(ss.get(id).unwrap().last_rect, Some(tab), "Tabgröße gemerkt");
        ss.undock(id);
        assert!(ss.is_detached(id));
        let h = window_hwnd(&ss, id);
        assert_eq!(ss.get(id).unwrap().window.as_ref().unwrap().client_rect(), (0, 0, 640, 480), "Innenmaß = Tabgröße");
        assert!(!ss.get(id).unwrap().embed);
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(ev.is_empty());
        assert!(ss.get(id).unwrap().window_shown);
        assert!(!winutil_visible(h), "im Test nie auf dem Desktop");
        // im Fenster: Steuerelement füllt die Innenfläche
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((0, 0, 640, 480, true)));

        ss.redock(id);
        assert!(!ss.is_detached(id));
        assert!(ss.get(id).unwrap().embed);
        assert!(!winutil::is_window(h), "Fenster zerstört");
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Redocked { id: x, from_window: false } if *x == id)));
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((10, 20, 640, 480, true)));
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(!has_event(&ev, |e| matches!(e, SessEvent::Redocked { .. })), "nur einmal");

        // Zurückholen über das Systemmenü des Fensters
        ss.undock(id);
        let h = window_hwnd(&ss, id);
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(h as _, windows_sys::Win32::UI::WindowsAndMessaging::WM_SYSCOMMAND, crate::rdp_window::ID_REDOCK as usize, 0);
        }
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Redocked { id: x, from_window: true } if *x == id)), "aus dem Fenster: Hauptfenster nach vorn");
        assert!(!ss.is_detached(id));
        assert!(!winutil::is_window(h));
        assert_eq!(ss.get(id).unwrap().state, SessState::Starting, "Sitzung läuft weiter");

        // Systemmenü, während `tick` kein Hauptfenster mitgibt: das zuletzt bekannte gilt. Ein
        // Kindfenster steht für das Steuerelement, sonst ginge das Zurückholen auch ohne Ziel
        ss.undock(id);
        let h = window_hwnd(&ss, id);
        let ctl = unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_CHILD};
            CreateWindowExW(0, winutil::wide("STATIC").as_ptr(), winutil::wide("").as_ptr(), WS_CHILD, 0, 0, 10, 10, h as _, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null())
        };
        assert!(!ctl.is_null());
        ss.get_mut(id).unwrap().rdp.as_mut().unwrap().set_test_hwnd(ctl as Hwnd);
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(h as _, windows_sys::Win32::UI::WindowsAndMessaging::WM_SYSCOMMAND, crate::rdp_window::ID_REDOCK as usize, 0);
        }
        let ev = ss.tick(None, None, None, false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Redocked { id: x, from_window: true } if *x == id)), "nicht still verloren");
        assert!(!ss.is_detached(id));
        assert!(!winutil::is_window(h));
        assert!(winutil::is_window(ctl as Hwnd), "Steuerelement lebt im Hauptfenster weiter");
        assert_eq!(unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetParent(ctl) } as Hwnd, main.hwnd());
    }

    #[cfg(windows)]
    #[test]
    fn close_detached_while_connecting() {
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Window), false).expect("Start");
        let h = window_hwnd(&ss, id);
        ss.tick(None, None, None, false, false);
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(h as _, windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE, 0, 0);
        }
        assert!(winutil::is_window(h), "WM_CLOSE allein zerstört nichts");
        let ev = ss.tick(None, None, None, false, false);
        let s = ss.get(id).unwrap();
        assert!(s.user_closed);
        assert_eq!(s.state, SessState::Closed);
        assert!(s.window.is_none() && s.rdp.is_none());
        assert!(!winutil::is_window(h), "nach dem Ende kein Fenster mehr");
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Closed { id: x, user_closed: true, .. } if *x == id)));
        assert!(!has_event(&ev, |e| matches!(e, SessEvent::Error(..))), "Abbruch ist kein Fehler");
    }

    #[cfg(windows)]
    #[test]
    fn lock_hides_detached() {
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Window), false).expect("Start");
        let h = window_hwnd(&ss, id);
        let shown = |ss: &Sessions| ss.get(id).unwrap().window_shown;
        assert!(ss.get(id).unwrap().window_front, "neu: beim ersten Zeigen nach vorn");
        ss.tick(None, None, None, false, false);
        assert!(shown(&ss));
        assert!(!ss.get(id).unwrap().window_front, "nur beim ersten Zeigen");
        // Dialog im Hauptfenster: das Fenster bleibt
        ss.tick(None, None, None, true, false);
        assert!(shown(&ss));
        ss.tick(None, None, None, true, true);
        assert!(!shown(&ss), "gesperrt: ausgeblendet");
        assert!(!ss.get(id).unwrap().window_front, "ohne Vollbild bleibt es beim Wiederzeigen, wie es war");
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((0, 0, 640, 480, false)));
        ss.tick(None, None, None, false, false);
        assert!(shown(&ss), "entsperrt: wieder da");
        assert!(!winutil_visible(h), "im Test nie auf dem Desktop");
        assert_eq!(ss.get(id).unwrap().state, SessState::Starting, "Sitzung läuft durch");
    }

    #[cfg(windows)]
    #[test]
    fn closing_tab_closes_window() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Tab), false).expect("Start");
        ss.tick(host, Some((0, 0, 640, 480)), Some(id), false, false);
        ss.undock(id);
        let h = window_hwnd(&ss, id);
        ss.close(id);
        let ev = ss.tick(host, Some((0, 0, 640, 480)), None, false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Closed { id: x, user_closed: true, .. } if *x == id)));
        assert!(!winutil::is_window(h));
        assert!(!ss.is_detached(id));
    }

    /// Lösen aus dem Tab-Kontextmenü: das Menü liegt gerade über der Sitzung, dort ist ein Loch
    /// ausgeschnitten und ein Dialog kann die Eingaben sperren. Im eigenen Fenster gilt beides nicht.
    #[cfg(windows)]
    #[test]
    fn undock_drops_holes_and_input_lock() {
        use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, GetWindowRgn, RGN_ERROR};
        let has_region = |h: Hwnd| unsafe {
            let rgn = CreateRectRgn(0, 0, 0, 0);
            let kind = GetWindowRgn(h as _, rgn);
            DeleteObject(rgn as _);
            kind != RGN_ERROR
        };
        let (main, control) = (fake_main(), fake_main());
        let (host, tab) = (Some(main.hwnd()), Some((0, 0, 640, 480)));
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Tab), false).expect("Start");
        ss.get_mut(id).unwrap().rdp.as_mut().unwrap().set_test_hwnd(control.hwnd());
        ss.set_cutouts(vec![(10, 10, 170, 200)]);
        ss.set_input_locked(true);
        ss.tick(host, tab, Some(id), false, false);
        assert!(has_region(control.hwnd()), "Loch unter dem Menü");
        ss.undock(id);
        ss.tick(host, tab, Some(id), false, false);
        assert!(ss.is_detached(id));
        assert!(!has_region(control.hwnd()), "ganzes Bild im eigenen Fenster");
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().input_wanted, Some(true));
        ss.get_mut(id).unwrap().rdp.as_mut().unwrap().set_test_hwnd(0);
    }

    fn closed(ev: &[SessEvent]) -> usize {
        ev.iter().filter(|e| matches!(e, SessEvent::Closed { .. })).count()
    }

    /// Ohne Prozess und ohne Fenster (Webseite im Standardbrowser) beendet das Schließen die Sitzung.
    #[test]
    fn session_without_process_can_be_closed() {
        let mut ss = Sessions::default();
        let w = WebSettings { display: 1, ..Default::default() };
        let id = ss.start(spec(ProtoSettings::Web(w), true), false).expect("Start");
        assert_eq!((ss.get(id).unwrap().pid, closed(&ss.tick(None, None, None, false, false))), (0, 0));
        ss.close(id);
        let ev = ss.tick(None, None, None, false, false);
        assert!(matches!(ev[..], [SessEvent::Closed { user_closed: true, .. }]));
        assert_eq!(closed(&ss.tick(None, None, None, false, false)), 0, "nur einmal");
    }

    /// Ein Web-Tab meldet sein Ende genau einmal, geschlossen wie gescheitert (ohne Fenster lässt
    /// sich die Ansicht nicht anlegen).
    #[cfg(windows)]
    #[test]
    fn web_tab_reports_its_end_once() {
        let (_g, dir) = data_dir();
        let mut ss = Sessions::default();
        let id = ss.start(spec(ProtoSettings::Web(WebSettings::default()), true), false).expect("Start");
        ss.close(id);
        assert_eq!(closed(&ss.tick(None, None, None, false, false)), 1);
        assert_eq!(closed(&ss.tick(None, None, None, false, false)), 0);
        ss.remove(id);
        let id = ss.start(spec(ProtoSettings::Web(WebSettings::default()), true), false).expect("Start");
        let ev = ss.tick(Some(0), Some((0, 0, 640, 480)), Some(id), false, false);
        assert!(matches!(ev[..], [SessEvent::Error(..), SessEvent::Closed { user_closed: false, .. }]), "{}", ev.len());
        assert_eq!(closed(&ss.tick(Some(0), Some((0, 0, 640, 480)), Some(id), false, false)), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_address_from_host() {
        let url = |host: &str| {
            let mut s = spec(ProtoSettings::Web(WebSettings::default()), true);
            s.host = host.into();
            plan(&s).unwrap().web_url.unwrap()
        };
        assert_eq!(url("switch01:8080/login"), "http://switch01:8080/login");
        assert_eq!(url("https://switch01"), "https://switch01");
        assert_eq!(url("2001:db8::5"), "http://[2001:db8::5]");
        assert_eq!(url("[2001:db8::5]:8080"), "http://[2001:db8::5]:8080");
    }

    /// Eingesetztes wird nicht noch einmal ersetzt: `%password%` in Beschreibung oder Zusatzdaten
    /// bleibt Text.
    #[test]
    fn placeholders_in_one_pass() {
        let mut s = spec(ProtoSettings::ExtApp(ExtAppSettings::default()), true);
        s.description = "siehe %password%".into();
        let nv = |n: &str, v: &str| NameValue { name: n.into(), value: v.into() };
        s.extra = vec![nv("ort", "%ip% %password%"), nv("ip", "10.0.0.1"), nv("ort", "zweiter")];
        assert_eq!(expand_placeholders("%description%", &s), "siehe %password%");
        assert_eq!(expand_placeholders("%ort%|%ip%", &s), "%ip% %password%|10.0.0.1");
        assert_eq!(expand_placeholders("-h %hostname% -p %password% 100% %nix%%name%", &s), format!("-h {} -p {} 100% %nix%{}", s.host, s.password, s.name));
    }

    /// `-proxycmd` in der eigenen Befehlszeile startet ein Programm auf dem Rechner dessen, der verbindet.
    #[test]
    fn own_command_line_with_proxy_command() {
        let with = |cmd: &str| {
            let p = PuttySettings { own_cmdline: true, cmdline: cmd.into(), builtin: Some(false), ..Default::default() };
            spec(ProtoSettings::Putty(p), true)
        };
        for (cmd, want) in [
            ("-ssh -proxycmd calc.exe -P 22", "calc.exe"),
            ("-proxycmd \"cmd /c start calc\" -ssh", "cmd /c start calc"),
            ("-proxycmd \"cmd /c \\\"a b\\\"\"", "cmd /c \"a b\""),
            ("-proxy\"cmd\" calc.exe", "calc.exe"),
            ("\"-PROXYCMD\" calc.exe", "calc.exe"),
            ("--proxycmd=calc.exe", "calc.exe"),
            ("-ssh -proxycmd", "-ssh -proxycmd"),
        ] {
            assert_eq!(needs_consent(&with(cmd)), Some(Consent::Proxy(want.into())), "{cmd}");
        }
        for cmd in ["", "-ssh -P 22 -C", "-load \"mein proxycmd\"", "-load proxycmd"] {
            assert_eq!(runs_foreign_program(&with(cmd)), None, "{cmd}");
        }
        // Nur, wenn die Befehlszeile auch gilt
        let mut s = with("-proxycmd calc.exe");
        if let ProtoSettings::Putty(p) = &mut s.settings {
            p.own_cmdline = false;
        }
        assert_eq!(runs_foreign_program(&s), None);
        if let ProtoSettings::Putty(p) = &mut s.settings {
            (p.own_cmdline, p.use_openssh) = (true, true);
        }
        assert_eq!(runs_foreign_program(&s), None);
        assert_eq!(runs_foreign_program(&rdp_spec(RdpDisplay::Tab)), None);
    }

    /// Schreibt PuTTY sein Protokoll in etwas anderes als eine Textdatei, wird gefragt.
    #[test]
    fn odd_putty_log_needs_consent() {
        let with = |file: &str| spec(ProtoSettings::Putty(PuttySettings { log_mode: 2, log_file: file.into(), builtin: Some(false), ..Default::default() }), true);
        for f in [r"C:\Logs\%name%.log", "putty.TXT", ""] {
            assert_eq!(needs_consent(&with(f)), None, "{f}");
        }
        for (f, path) in [(r"C:\Autostart\x.bat", r"C:\Autostart\x.bat"), (r"C:\x.%hostname%", r"C:\x.srv1"), ("x.bat:.log", "x.bat:.log"), ("x.log.", "x.log.")] {
            assert_eq!(needs_consent(&with(f)), Some(Consent::Log(path.into())), "{f}");
        }
        let own = |cmd: &str| spec(ProtoSettings::Putty(PuttySettings { own_cmdline: true, cmdline: cmd.into(), builtin: Some(false), ..Default::default() }), true);
        assert_eq!(needs_consent(&own("-ssh -sessionlog c:\\t\\a.log")), None);
        assert_eq!(needs_consent(&own("-ssh -sshrawlog \"c:\\t x\\a.cmd\"")), Some(Consent::Log("c:\\t x\\a.cmd".into())));
    }

    /// Eine Verbindung der Art Externe Anwendung zeigt vor dem Start ihre Befehlszeile, nie das Kennwort. Ändert sich etwas, wird
    /// wieder gefragt.
    #[test]
    fn external_program_needs_consent() {
        let app = |params: &str| spec(ProtoSettings::ExtApp(ExtAppSettings { program: "tool.exe".into(), params: params.into(), ..Default::default() }), true);
        let c = needs_consent(&app("-h %hostname% -p %password%")).unwrap();
        assert_eq!(c, Consent::Program("tool.exe\n-h srv1 -p ****".into()));
        let mut other = app("-h %hostname% -p %password%");
        other.password = "anders".into();
        assert_eq!(needs_consent(&other).unwrap().id(), c.id(), "neues Kennwort fragt nicht wieder");
        other.host = "srv2".into();
        assert_ne!(needs_consent(&other).unwrap().id(), c.id());
        assert_ne!(Consent::Proxy("x".into()).id(), Consent::Program("x".into()).id());
    }

    /// Ein Wert aus der Datenbank bleibt ein Argument, an eine Shell geht keiner mit ihren Sonderzeichen.
    #[test]
    fn values_do_not_become_arguments() {
        let mut s = spec(ProtoSettings::default_for(Protocol::Rdp), true);
        s.name = r#"x" --run "calc"#.into();
        assert_eq!(argv(&expand_args("tool.exe", "-n \"%name%\" -h %hostname%", &s).unwrap()), ["-n", s.name.as_str(), "-h", "srv1"]);
        s.name = r"C:\Ordner\".into();
        assert_eq!(argv(&expand_args("tool.exe", "\"%name%\" ende", &s).unwrap()), [s.name.as_str(), "ende"]);
        assert_eq!(expand_args("tool.exe", "\"%name%\" %name%", &s).unwrap(), r#""C:\Ordner\\" C:\Ordner\"#);
        s.name = "a & calc".into();
        assert!(expand_args("tool.exe", "%name%", &s).is_ok());
        for exe in ["cmd", r"C:\Windows\System32\CMD.EXE", "\"C:\\x y\\start.bat\"", "powershell.exe", "pwsh"] {
            let e = expand_args(exe, "/c echo %name%", &s).unwrap_err();
            assert!(e.contains("%name%"), "{exe}: {e}");
            assert!(expand_args(exe, "/c echo %hostname%", &s).is_ok(), "{exe}: ungenutzt");
        }
        s.name = "x’; calc".into();
        assert!(expand_args("pwsh", "-c '%name%'", &s).is_err());
    }

    /// In den Standardbrowser geht nur http und https, nie eine Datei oder ein anderes Programm.
    #[test]
    fn only_web_addresses_open() {
        let web = |url: &str, display| {
            let mut s = spec(ProtoSettings::Web(WebSettings { display, ..Default::default() }), true);
            s.host = url.into();
            plan(&s)
        };
        for d in [0, 1] {
            for u in ["file://C:\\Windows\\System32\\calc.exe", "FILE:///C:/x.exe", "ms-msdt://x", "search-ms://x", "://x"] {
                assert!(web(u, d).is_err(), "{u}");
            }
            for u in ["https://srv1/x", "HTTP://srv1", "srv1", "::1", "srv1:8080/a"] {
                assert!(web(u, d).is_ok(), "{u}");
            }
        }
    }

    /// Das Ziel eines fremden VNC-Viewers ist nie eine Option.
    #[test]
    fn vnc_target_is_no_option() {
        let exe = std::env::current_exe().unwrap().display().to_string();
        let with = |host: &str| {
            let mut s = spec(ProtoSettings::Vnc(VncSettings { builtin: false, app: VncApp::TightVnc, ..Default::default() }), true);
            (s.host, s.vnc_cfg.tightvnc_path) = (host.into(), exe.clone());
            plan(&s)
        };
        for h in ["-optionsfile=x", "/x", "srv1 -x", "srv1\nx=1", "srv1\"x"] {
            assert!(with(h).is_err(), "{h}");
        }
        let l = with("srv1").unwrap();
        for f in l.temp_files.iter().chain(&l.secret_files) {
            let _ = std::fs::remove_file(f);
        }
    }

    // Eigenes Vollbild. Die Fenster bleiben unsichtbar (`enter_fullscreen` zeigt nichts, die Leiste
    // folgt dem unsichtbaren Sitzungsfenster), geprüft werden Lage, Herkunft und Ereignisse.

    #[cfg(windows)]
    fn outer_rect(h: Hwnd) -> (i32, i32, i32, i32) {
        let mut r: windows_sys::Win32::Foundation::RECT = unsafe { std::mem::zeroed() };
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(h as _, &mut r) };
        (r.left, r.top, r.right, r.bottom)
    }

    #[cfg(windows)]
    fn post(ss: &Sessions, id: u64, e: crate::rdp_window::WinEvent) {
        crate::rdp_window::post_event(window_hwnd(ss, id) as _, e);
    }

    #[cfg(windows)]
    fn fs_of(ss: &Sessions, id: u64) -> (bool, Option<FsFrom>, bool) {
        let s = ss.get(id).unwrap();
        (s.window.as_ref().is_some_and(|w| w.is_fullscreen()), s.fs_from, s.rdp.as_ref().unwrap().fullscreen_flag())
    }

    /// Vollbild aus dem Tab: eigenes Fenster randlos über dem Monitor des Hauptfensters, Herkunft
    /// Tab. "Wiederherstellen" der Leiste hängt die Sitzung zurück in den Tab und meldet `Redocked`
    /// (die App wählt den Tab und holt das Hauptfenster nach vorn).
    #[cfg(windows)]
    #[test]
    fn fullscreen_from_tab_returns_to_tab() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let tab = (10, 20, 640, 480);
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Tab), false).expect("Start");
        ss.tick(host, Some(tab), Some(id), false, false);
        assert!(!ss.is_fullscreen(id));
        ss.fullscreen(id);
        assert!(ss.is_detached(id) && ss.is_fullscreen(id));
        assert_eq!(fs_of(&ss, id), (true, Some(FsFrom::Tab), true));
        let h = window_hwnd(&ss, id);
        let mon = crate::rdp_window::monitor_rect(main.hwnd());
        assert_eq!(outer_rect(h), mon, "randlos über dem Monitor des Hauptfensters");
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(ev.is_empty(), "eigenes Setzen von FullScreen ist kein neuer Wunsch");
        let s = ss.get(id).unwrap();
        assert!(s.window_shown && !s.embed);
        assert_eq!(s.rdp.as_ref().unwrap().placed, Some((0, 0, mon.2 - mon.0, mon.3 - mon.1, true)), "Steuerelement füllt den Monitor");
        assert!(!winutil_visible(h), "im Test nie auf dem Desktop");

        post(&ss, id, crate::rdp_window::WinEvent::LeaveFullscreen);
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Redocked { id: x, from_window: true } if *x == id)));
        assert!(!ss.is_detached(id));
        assert!(!winutil::is_window(h), "Fenster zu");
        let s = ss.get(id).unwrap();
        assert_eq!((s.fs_from, s.rdp.as_ref().unwrap().fullscreen_flag()), (None, false));
        assert_eq!(s.rdp.as_ref().unwrap().placed, Some((10, 20, 640, 480, true)), "wieder im Tab");
        assert_eq!(s.state, SessState::Starting, "Sitzung läuft weiter");
    }

    /// Vollbild aus dem gelösten Fenster: Herkunft Fenster; "Wiederherstellen" lässt das Fenster mit
    /// Rahmen und alter Größe stehen. "Schließen" der Leiste trennt wie X im Fenster.
    #[cfg(windows)]
    #[test]
    fn fullscreen_from_window_stays_window() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Window), false).expect("Start");
        ss.tick(host, None, None, false, false);
        let h = window_hwnd(&ss, id);
        let before = outer_rect(h);
        ss.fullscreen(id);
        assert_eq!(fs_of(&ss, id), (true, Some(FsFrom::Window), true));
        assert_eq!(outer_rect(h), crate::rdp_window::monitor_rect(h), "Monitor des Fensters");
        ss.tick(host, None, None, false, false);
        post(&ss, id, crate::rdp_window::WinEvent::LeaveFullscreen);
        let ev = ss.tick(host, None, None, false, false);
        assert!(!has_event(&ev, |e| matches!(e, SessEvent::Redocked { .. })));
        assert!(ss.is_detached(id));
        assert_eq!(window_hwnd(&ss, id), h, "dasselbe Fenster");
        assert_eq!(fs_of(&ss, id), (false, None, false));
        assert_eq!(outer_rect(h), before, "Platz wie vorher");
        assert_eq!(ss.get(id).unwrap().window.as_ref().unwrap().client_rect(), (0, 0, 640, 480));
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((0, 0, 640, 480, true)));
        // nochmal hinein, dann "Schließen" der Leiste
        ss.fullscreen(id);
        post(&ss, id, crate::rdp_window::WinEvent::Close);
        let ev = ss.tick(host, None, None, false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Closed { id: x, user_closed: true, .. } if *x == id)));
        assert!(!winutil::is_window(h));
    }

    /// Art "Vollbild" startet gleich im eigenen Fenster im Vollbild (Herkunft Tab), das
    /// Steuerelement weiß es schon vor dem Anlegen. Strg+Alt+Pause verlässt es zurück in den Tab und
    /// geht von dort wieder hinein.
    #[cfg(windows)]
    #[test]
    fn fullscreen_kind_starts_in_fullscreen() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let tab = (10, 20, 640, 480);
        let mut ss = Sessions::default();
        // Hauptfenster bekannt machen, wie in der App vor dem ersten Verbinden
        ss.tick(host, Some(tab), None, false, false);
        let id = ss.start(rdp_spec(RdpDisplay::Fullscreen), false).expect("Start");
        assert!(ss.is_detached(id));
        assert_eq!(fs_of(&ss, id), (true, Some(FsFrom::Tab), true));
        let h = window_hwnd(&ss, id);
        let mon = crate::rdp_window::monitor_rect(main.hwnd());
        assert_eq!(outer_rect(h), mon);
        assert!(ss.get(id).unwrap().window.as_ref().unwrap().is_fs_session(), "Maximieren heißt dort Vollbild");
        ss.tick(host, Some(tab), Some(id), false, false);
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((0, 0, mon.2 - mon.0, mon.3 - mon.1, true)));
        assert!(!winutil_visible(h));

        // Strg+Alt+Pause: heraus, zurück in den Tab
        ss.get_mut(id).unwrap().rdp.as_mut().unwrap().set_test_fullscreen_request(false);
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Redocked { id: x, from_window: true } if *x == id)));
        assert!(!ss.is_detached(id) && !winutil::is_window(h));
        // Strg+Alt+Pause im Tab: wieder hinein, Herkunft Tab
        ss.get_mut(id).unwrap().rdp.as_mut().unwrap().set_test_fullscreen_request(true);
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(ev.is_empty());
        assert_eq!(fs_of(&ss, id), (true, Some(FsFrom::Tab), true));
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((0, 0, mon.2 - mon.0, mon.3 - mon.1, true)), "gleich im selben Durchlauf an seinem Platz");
        // Wunsch, der schon gilt: nichts
        ss.get_mut(id).unwrap().rdp.as_mut().unwrap().set_test_fullscreen_request(true);
        ss.tick(host, Some(tab), Some(id), false, false);
        assert_eq!(fs_of(&ss, id), (true, Some(FsFrom::Tab), true));
    }

    /// Maximieren im Fenster: bei Art "Vollbild" Vollbild (Herkunft Fenster), bei Art "Fenster"
    /// bleibt Maximieren Maximieren (das Fenster fängt es nicht ab).
    #[cfg(windows)]
    #[test]
    fn maximize_goes_fullscreen_only_for_fullscreen_kind() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsZoomed, SendMessageW, SC_MAXIMIZE, WM_SYSCOMMAND};
        let main = fake_main();
        let host = Some(main.hwnd());
        let tab = (10, 20, 640, 480);
        let mut ss = Sessions::default();
        ss.tick(host, Some(tab), None, false, false);
        let id = ss.start(rdp_spec(RdpDisplay::Fullscreen), false).expect("Start");
        post(&ss, id, crate::rdp_window::WinEvent::LeaveFullscreen);
        ss.tick(host, Some(tab), Some(id), false, false);
        assert!(!ss.is_detached(id), "im Tab");
        ss.undock(id);
        let h = window_hwnd(&ss, id);
        assert_eq!(fs_of(&ss, id), (false, None, false));
        unsafe { SendMessageW(h as _, WM_SYSCOMMAND, SC_MAXIMIZE as usize, 0) };
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(ev.is_empty());
        assert_eq!(fs_of(&ss, id), (true, Some(FsFrom::Window), true));
        assert_eq!(unsafe { IsZoomed(h as _) }, 0, "Vollbild statt maximiert");
        assert_eq!(outer_rect(h), crate::rdp_window::monitor_rect(h));
        assert!(!winutil_visible(h));

        let id2 = ss.start(rdp_spec(RdpDisplay::Window), false).expect("Start");
        assert!(!ss.get(id2).unwrap().window.as_ref().unwrap().is_fs_session(), "Art Fenster: Maximieren bleibt Maximieren");
    }

    /// Sperren blendet das Vollbildfenster aus, danach steht das Vollbild wieder.
    #[cfg(windows)]
    #[test]
    fn lock_keeps_fullscreen() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Window), false).expect("Start");
        ss.fullscreen(id);
        let h = window_hwnd(&ss, id);
        let mon = crate::rdp_window::monitor_rect(h);
        ss.tick(host, None, None, false, false);
        assert!(ss.get(id).unwrap().window_shown);
        assert!(!ss.get(id).unwrap().window_front);
        ss.tick(host, None, None, false, true);
        assert!(!ss.get(id).unwrap().window_shown, "gesperrt: ausgeblendet");
        assert!(ss.get(id).unwrap().window_front, "beim Entsperren nach vorn holen");
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((0, 0, mon.2 - mon.0, mon.3 - mon.1, false)));
        ss.tick(host, None, None, false, false);
        assert!(ss.get(id).unwrap().window_shown, "entsperrt: wieder da");
        assert!(!ss.get(id).unwrap().window_front, "beim Wiederzeigen nach vorn geholt");
        assert_eq!(fs_of(&ss, id), (true, Some(FsFrom::Window), true), "Vollbild steht noch");
        assert_eq!(outer_rect(h), mon);
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((0, 0, mon.2 - mon.0, mon.3 - mon.1, true)));
        assert!(!winutil_visible(h));
    }

    /// Leiste weggezogen: Vollbild aus, Fenster unter dem Zeiger, die Herkunft bleibt; losgelassen
    /// (im Test ist die Taste gleich oben) wieder Vollbild auf dem Monitor, wo das Fenster jetzt
    /// steht. Ebenso über das Ende des Verschiebens (`Dropped`).
    #[cfg(windows)]
    #[test]
    fn pulled_bar_detaches_and_drops_back_into_fullscreen() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let tab = (10, 20, 640, 480);
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Tab), false).expect("Start");
        ss.tick(host, Some(tab), Some(id), false, false);
        ss.fullscreen(id);
        let h = window_hwnd(&ss, id);
        ss.tick(host, Some(tab), Some(id), false, false);
        if crate::rdp_window::primary_button_down() {
            return; // jemand hält gerade die Maustaste, dann hinge das Fenster wirklich an der Maus
        }
        let mon = crate::rdp_window::monitor_rect(main.hwnd());
        let (cx, cy) = ((mon.0 + mon.2) / 2, mon.1 + 200);
        post(&ss, id, crate::rdp_window::WinEvent::Detach { x: cx, y: cy });
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(!has_event(&ev, |e| matches!(e, SessEvent::Redocked { .. })), "bleibt gelöst");
        assert_eq!(fs_of(&ss, id), (true, Some(FsFrom::Tab), true), "losgelassen: wieder Vollbild");
        assert_eq!(outer_rect(h), crate::rdp_window::monitor_rect(h));
        // Ende des Verschiebens ohne vorheriges Wegziehen ändert nichts
        post(&ss, id, crate::rdp_window::WinEvent::Dropped);
        ss.tick(host, Some(tab), Some(id), false, false);
        assert_eq!(fs_of(&ss, id), (true, Some(FsFrom::Tab), true));
        // Herkunft Tab bleibt über das Wegziehen: "Wiederherstellen" geht in den Tab
        post(&ss, id, crate::rdp_window::WinEvent::LeaveFullscreen);
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Redocked { id: x, from_window: true } if *x == id)));
    }

    /// Art "Vollbild" folgt der Fläche, in der die Sitzung hängt (auch ohne den Haken "Dynamische
    /// Auflösung"): nach "Wiederherstellen" der Tabgröße und deren Änderungen, im Vollbild dem
    /// Monitor (einmal, sofort, nicht nochmal über `place`). Art Tab ohne Haken folgt nicht.
    #[cfg(windows)]
    #[test]
    fn fullscreen_kind_follows_its_area() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let tab = (10, 20, 640, 480);
        let settle = || std::thread::sleep(Duration::from_millis(450));
        let mut ss = Sessions::default();
        ss.tick(host, Some(tab), None, false, false);
        let mut spec = rdp_spec(RdpDisplay::Fullscreen);
        if let ProtoSettings::Rdp(r) = &mut spec.settings {
            r.dynamic_resolution = false;
        }
        let id = ss.start(spec, false).expect("Start");
        let sizes = |ss: &Sessions| ss.get(id).unwrap().rdp.as_ref().unwrap().test_sizes();
        // `place` arbeitet nur mit einem Fenster des Steuerelements: ein unsichtbares Kindfenster
        // steht dafür
        let ctl = |parent: Hwnd| unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_CHILD};
            CreateWindowExW(0, winutil::wide("STATIC").as_ptr(), winutil::wide("").as_ptr(), WS_CHILD, 0, 0, 10, 10, parent as _, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) as Hwnd
        };
        let c = ctl(window_hwnd(&ss, id));
        assert!(c != 0);
        let rdp = ss.get_mut(id).unwrap().rdp.as_mut().unwrap();
        rdp.set_test_hwnd(c);
        rdp.set_test_logged_in();
        post(&ss, id, crate::rdp_window::WinEvent::LeaveFullscreen);
        ss.tick(host, Some(tab), Some(id), false, false);
        assert!(!ss.is_detached(id), "im Tab");
        assert_eq!(sizes(&ss).1, Some((640, 480)), "Tabgröße wartet ab");
        settle();
        ss.tick(host, Some(tab), Some(id), false, false);
        assert_eq!(sizes(&ss), ((640, 480), None), "Gegenstelle hat die Tabgröße");
        assert_eq!(ss.resolution(id), Some(((640, 480), None)), "Anzeige folgt der Gegenstelle");
        // Tab wird größer: folgt
        let big = (10, 20, 900, 600);
        ss.tick(host, Some(big), Some(id), false, false);
        settle();
        ss.tick(host, Some(big), Some(id), false, false);
        assert_eq!(sizes(&ss), ((900, 600), None));
        assert_eq!(ss.resolution(id), Some(((900, 600), None)));
        // wieder ins Vollbild: Monitorgröße sofort, `place` schickt sie nicht nochmal
        ss.fullscreen(id);
        let mon = crate::rdp_window::monitor_rect(main.hwnd());
        let mon_size = (mon.2 - mon.0, mon.3 - mon.1);
        assert_eq!(sizes(&ss), (mon_size, None), "fit_fullscreen");
        ss.tick(host, Some(big), Some(id), false, false);
        assert_eq!(sizes(&ss), (mon_size, None), "nichts doppelt, nichts wartet");

        // Art Tab ohne Haken: bleibt bei ihrer Größe
        let mut spec = rdp_spec(RdpDisplay::Tab);
        if let ProtoSettings::Rdp(r) = &mut spec.settings {
            r.dynamic_resolution = false;
        }
        let id2 = ss.start(spec, false).expect("Start");
        let c2 = ctl(main.hwnd());
        let rdp = ss.get_mut(id2).unwrap().rdp.as_mut().unwrap();
        rdp.set_test_hwnd(c2);
        rdp.set_test_logged_in();
        ss.tick(host, Some(tab), Some(id2), false, false);
        settle();
        ss.tick(host, Some(tab), Some(id2), false, false);
        assert_eq!(ss.get(id2).unwrap().rdp.as_ref().unwrap().test_sizes(), ((0, 0), None), "Art Tab ohne Haken folgt nicht");
        assert_eq!(ss.resolution(id2), None, "noch keine Auflösung bekannt");
        ss.get_mut(id2).unwrap().rdp.as_mut().unwrap().set_demo_resolution((1280, 960));
        assert_eq!(ss.resolution(id2), Some(((1280, 960), Some((640, 480)))), "gestreckt auf die Tabfläche");
    }

    /// "In Tab zurückholen" mitten im Vollbild: das Steuerelement erfährt das Ende des Vollbilds,
    /// die Herkunft ist vergessen.
    #[cfg(windows)]
    #[test]
    fn redock_from_fullscreen() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let tab = (10, 20, 640, 480);
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Window), false).expect("Start");
        ss.tick(host, Some(tab), Some(id), false, false);
        ss.fullscreen(id);
        ss.redock(id);
        let ev = ss.tick(host, Some(tab), Some(id), false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Redocked { id: x, from_window: false } if *x == id)));
        let s = ss.get(id).unwrap();
        assert!(s.window.is_none() && s.fs_from.is_none() && s.bar_pinned);
        assert!(!s.rdp.as_ref().unwrap().fullscreen_flag());
        assert_eq!(s.rdp.as_ref().unwrap().placed, Some((10, 20, 640, 480, true)));
    }

    /// Sitzung für Bildschirmfotos: nie verbinden, gelöst ohne sichtbares Fenster.
    #[cfg(windows)]
    #[test]
    fn offline_session_for_screenshots() {
        let mut ss = Sessions::default();
        let id = ss.start_offline(rdp_spec(RdpDisplay::Tab)).expect("Start");
        assert!(ss.get(id).unwrap().rdp.as_ref().unwrap().is_offline());
        ss.undock(id);
        assert!(ss.is_detached(id));
        ss.tick(None, None, Some(id), false, false);
        assert!(ss.get(id).unwrap().window_shown);
        assert!(!winutil_visible(window_hwnd(&ss, id)));
    }

    #[cfg(windows)]
    #[test]
    fn redock_respects_blocked() {
        let main = fake_main();
        let host = Some(main.hwnd());
        let tab = (5, 6, 640, 480);
        let mut ss = Sessions::default();
        let id = ss.start(rdp_spec(RdpDisplay::Window), false).expect("Start");
        let h = window_hwnd(&ss, id);
        ss.tick(host, Some(tab), Some(id), false, false);
        ss.redock(id);
        assert!(!winutil::is_window(h), "Fenster weg");
        ss.tick(host, Some(tab), Some(id), true, false);
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((5, 6, 640, 480, false)), "im Hauptfenster, aber verdeckt");
        ss.tick(host, Some(tab), Some(id), false, false);
        assert_eq!(ss.get(id).unwrap().rdp.as_ref().unwrap().placed, Some((5, 6, 640, 480, true)));
    }

    /// PuTTY-Einstellung mit `builtin`, sonst Vorgabe; ssh.exe laut Test-Haken
    fn term_spec(dir: &std::path::Path, p: PuttySettings, ssh: Result<PathBuf, String>) -> LaunchSpec {
        test_hook::SSH_READY.with(|h| *h.borrow_mut() = Some(ssh));
        let exe = dir.join("putty.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        let mut s = spec(ProtoSettings::Putty(p), false);
        s.protocol = Protocol::Putty;
        s.putty_cfg.putty_path = exe.display().to_string();
        s
    }

    fn ssh_ok() -> Result<PathBuf, String> {
        Ok(PathBuf::from("C:\\Windows\\System32\\OpenSSH\\ssh.exe"))
    }

    /// Vorgabe ohne Merkmale, die nur PuTTY kann: eingebautes Terminal, kein Programm, keine Datei,
    /// auch für Leser (das Kennwort zeigt es nie)
    #[cfg(windows)]
    #[test]
    fn builtin_putty_connection_plans_terminal() {
        let (_g, dir) = data_dir();
        let l = plan(&term_spec(&dir, PuttySettings::default(), ssh_ok())).expect("Plan");
        assert!(l.term_builtin && l.term_fail.is_none() && l.term_note.is_none());
        assert!(l.exe.is_empty() && l.args.is_empty() && l.temp_files.is_empty() && l.secret_files.is_empty() && l.putty_profile.is_none());
        let mut ss = Sessions::default();
        let id = ss.start(term_spec(&dir, PuttySettings::default(), ssh_ok()), false).expect("Start");
        let s = ss.get(id).unwrap();
        assert!(s.term.is_some() && s.pid == 0 && s.embed && s.focus_pending);
        test_hook::LAUNCHED.with(|v| assert!(v.borrow().is_empty(), "kein Programm gestartet"));
        let mut empty = term_spec(&dir, PuttySettings::default(), ssh_ok());
        empty.host = "  ".into();
        assert!(plan(&empty).is_err());
    }

    /// Eigene Befehlszeile kann nur PuTTY: wie bisher
    #[cfg(windows)]
    #[test]
    fn putty_only_settings_plan_putty() {
        set_putty(Some((0, 81, 0, 0)));
        let (_g, dir) = data_dir();
        test_hook::LAUNCHED.with(|v| v.borrow_mut().clear());
        let p = PuttySettings { own_cmdline: true, cmdline: "-ssh".into(), ..Default::default() };
        let l = plan(&term_spec(&dir, p, ssh_ok())).expect("Plan");
        assert!(!l.term_builtin && l.exe.ends_with("putty.exe") && l.args.contains("srv1"), "{}", l.args);
        remove(&l);
        // Ausdrücklich PuTTY gewählt, obwohl das Terminal alles könnte
        let l = plan(&term_spec(&dir, PuttySettings { builtin: Some(false), profile: "rdpm-test".into(), ..Default::default() }, ssh_ok())).expect("Plan");
        assert!(!l.term_builtin && l.exe.ends_with("putty.exe"));
        remove(&l);
    }

    /// ssh.exe fehlt oder ist zu alt: PuTTY startet, im Logbuch steht der Grund
    #[cfg(windows)]
    #[test]
    fn missing_ssh_falls_back_to_putty() {
        set_putty(Some((0, 81, 0, 0)));
        let (_g, dir) = data_dir();
        test_hook::LAUNCHED.with(|v| v.borrow_mut().clear());
        // Profil gesetzt: legt nichts in der Registry an; gewählt ist trotzdem das Terminal
        let p = PuttySettings { builtin: Some(true), profile: "rdpm-test".into(), ..Default::default() };
        let why = "ssh.exe ist zu alt (Version 7.7)".to_string();
        let l = plan(&term_spec(&dir, p.clone(), Err(why.clone()))).expect("Plan");
        assert!(!l.term_builtin && l.exe.ends_with("putty.exe"));
        assert!(l.term_note.as_deref().is_some_and(|n| n.contains(&why) && n.contains("PuTTY")), "{:?}", l.term_note);
        remove(&l);
        let mut ss = Sessions::default();
        let id = ss.start(term_spec(&dir, p, Err(why.clone())), false).expect("Start");
        assert!(ss.get(id).unwrap().term.is_none());
        test_hook::LAUNCHED.with(|v| assert!(v.borrow().iter().any(|(exe, ..)| exe.ends_with("putty.exe"))));
        let ev = ss.tick(None, None, None, false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Notice(i, t) if *i == id && t.contains(&why))));
        assert!(!has_event(&ss.tick(None, None, None, false, false), |e| matches!(e, SessEvent::Notice(..))), "einmal");
    }

    #[test]
    fn term_fallback_order() {
        assert_eq!(term_fallback(true, true), TermFallback::Putty);
        assert_eq!(term_fallback(true, false), TermFallback::Putty);
        assert_eq!(term_fallback(false, true), TermFallback::Console);
        assert_eq!(term_fallback(false, false), TermFallback::Message);
    }

    /// Ausschnitt des Hauptfensters für den Screenshot des Terminals
    #[test]
    fn crop_takes_tab_area() {
        let (w, h) = (4u32, 3u32);
        let px: Vec<u8> = (0..w * h).flat_map(|i| [i as u8, 0, 0, 255]).collect();
        let (cw, ch, out) = crop(w, h, &px, (1, 1, 2, 2)).unwrap();
        assert_eq!((cw, ch), (2, 2));
        assert_eq!(out.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [5, 6, 9, 10]);
        // Am Rand beschnitten, außerhalb nichts
        assert_eq!(crop(w, h, &px, (3, 2, 5, 5)).map(|c| (c.0, c.1)), Some((1, 1)));
        assert!(crop(w, h, &px, (10, 0, 2, 2)).is_none());
        assert!(crop(w, h, &px, (0, 0, 0, 2)).is_none());
    }

    /// Meldung statt Terminal (`fail`): endet beim ersten `tick` wie jeder Fehler
    #[cfg(windows)]
    #[test]
    fn failed_terminal_ends_on_first_tick() {
        let (_g, dir) = data_dir();
        let mut ss = Sessions::default();
        let id = ss.start(term_spec(&dir, PuttySettings::default(), ssh_ok()), false).expect("Start");
        ss.term_mut(id).unwrap().fail("ssh.exe fehlt".into());
        let ev = ss.tick(None, None, Some(id), false, false);
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Error(i, t) if *i == id && t == "ssh.exe fehlt")));
        assert!(has_event(&ev, |e| matches!(e, SessEvent::Closed { id: i, user_closed: false, .. } if *i == id)));
        assert_eq!(ss.get(id).unwrap().state, SessState::Closed);
        assert_eq!(ss.active_count(), 0);
        assert!(ss.get(id).unwrap().keeps_tab());
    }
}
