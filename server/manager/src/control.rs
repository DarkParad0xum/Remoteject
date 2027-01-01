//! Welcher Server verwaltet wird (Dienst oder der im selben Ordner) und wie er startet, anhält und steht.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use frameject::i18n::{t, tf};
use frameject::winutil::wide;
use remoteject_server::home::{Home, SERVICE};
use remoteject_server::instance;
use windows_sys::Win32::Foundation::{ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_NOT_ACTIVE};
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::form::Form;

pub const SERVER_EXE: &str = "remoteject-server.exe";

/// So lange darf der Server zum Starten brauchen, und beim Anhalten für laufende Uploads (dort wartet er selbst 20 Sekunden).
const PATIENCE: Duration = Duration::from_secs(40);
const STEP: Duration = Duration::from_millis(100);
/// Der Dienst meldet sich als gestartet, bevor er den Port belegt. Bleibt er so lange oben, läuft er wirklich.
const SETTLE: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Start,
    Stop,
    Restart,
}

impl Action {
    pub fn arg(self) -> &'static str {
        match self {
            Action::Start => "start",
            Action::Stop => "stop",
            Action::Restart => "restart",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Stopped,
    Starting,
    Running,
    Stopping,
    /// Läuft unter einem anderen Konto oder mit höheren Rechten
    Foreign,
    /// Die exe des Servers fehlt im Ordner
    Missing,
}

impl Status {
    pub fn text(self) -> &'static str {
        match self {
            Status::Stopped => t("Angehalten", "Stopped"),
            Status::Starting => t("Startet ...", "Starting ..."),
            Status::Running => t("Läuft", "Running"),
            Status::Stopping => t("Hält an ...", "Stopping ..."),
            Status::Foreign => t("Läuft unter einem anderen Konto", "Running under another account"),
            Status::Missing => t("Server fehlt", "Server is missing"),
        }
    }

    pub fn allows(self, action: Action) -> bool {
        match action {
            Action::Start => self == Status::Stopped,
            Action::Stop | Action::Restart => self == Status::Running,
        }
    }
}

#[derive(Clone)]
pub struct Target {
    pub home: Home,
    /// Ordner dieser exe und der des Servers
    pub dir: PathBuf,
    pub service: bool,
    /// Beispielwerte für ein Foto
    pub sample: bool,
}

impl Target {
    /// Gehört der eingetragene Dienst zu diesem Ordner, geht es um ihn, sonst um den Server im Ordner.
    pub fn find() -> Target {
        let dir = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.to_path_buf())).unwrap_or_else(|| ".".into());
        let same = |a: &Path, b: &Path| matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b);
        if service_exe().is_some_and(|e| e.parent().is_some_and(|p| same(p, &dir))) {
            Target { home: Home::service().0, dir, service: true, sample: false }
        } else {
            Target::folder(&dir)
        }
    }

    pub fn folder(dir: &Path) -> Target {
        Target { home: Home::beside(dir), dir: dir.into(), service: false, sample: false }
    }

    pub fn sample() -> Target {
        let program_data = Path::new("C:\\ProgramData\\Remoteject-Server");
        Target { home: Home::beside(program_data), dir: "C:\\Program Files\\Remoteject-Server".into(), service: true, sample: true }
    }

    /// Was für den Server gilt, wenn `form` in der Datei steht.
    pub fn effective(&self, form: &Form) -> Form {
        if self.service { form.clone() } else { form.below(|k| std::env::var(k).ok()) }
    }

    pub fn status(&self) -> Status {
        if self.sample {
            return Status::Running;
        }
        if self.service {
            return match Service::open(SERVICE_QUERY_STATUS).and_then(|s| s.state()) {
                Ok(SERVICE_RUNNING) => Status::Running,
                Ok(SERVICE_START_PENDING | SERVICE_CONTINUE_PENDING) => Status::Starting,
                Ok(SERVICE_STOP_PENDING) => Status::Stopping,
                Ok(_) => Status::Stopped,
                Err(_) => Status::Missing,
            };
        }
        match instance::state(&self.dir) {
            instance::State::Running => Status::Running,
            instance::State::Foreign => Status::Foreign,
            instance::State::Stopped if !self.dir.join(SERVER_EXE).is_file() => Status::Missing,
            instance::State::Stopped => Status::Stopped,
        }
    }

    /// Führt die Aktion aus und wartet, bis sie gewirkt hat. Beim Dienst mit Adminrechten.
    pub fn act(&self, action: Action) -> Result<(), String> {
        if action != Action::Start {
            self.stop()?;
        }
        if action != Action::Stop {
            self.start()?;
        }
        Ok(())
    }

    fn start(&self) -> Result<(), String> {
        if self.service {
            self.start_service()
        } else {
            self.start_in_folder()
        }
    }

    fn stop(&self) -> Result<(), String> {
        let failed = |e: std::io::Error| tf("Der Server ließ sich nicht anhalten: {}", "The server could not be stopped: {}", &[&e.to_string()]);
        if self.service {
            let s = Service::open(SERVICE_STOP | SERVICE_QUERY_STATUS).map_err(failed)?;
            s.stop().map_err(failed)?;
        } else if self.status() == Status::Foreign || self.status() == Status::Running {
            instance::ask_to_stop(&self.dir).map_err(failed)?;
        }
        let until = Instant::now() + PATIENCE;
        while !matches!(self.status(), Status::Stopped | Status::Missing) {
            if Instant::now() > until {
                return Err(t("Der Server hält nicht an. Vielleicht läuft noch ein großer Upload, bitte gleich noch einmal versuchen.", "The server does not stop. A large upload may still be running, please try again in a moment.").into());
            }
            std::thread::sleep(STEP);
        }
        Ok(())
    }

    fn start_service(&self) -> Result<(), String> {
        let failed = |e: std::io::Error| tf("Der Dienst ließ sich nicht starten: {}", "The service could not be started: {}", &[&e.to_string()]);
        let s = Service::open(SERVICE_START | SERVICE_QUERY_STATUS).map_err(failed)?;
        s.start().map_err(failed)?;
        let begin = Instant::now();
        let mut up: Option<Instant> = None;
        loop {
            match s.state().map_err(failed)? {
                SERVICE_RUNNING if up.get_or_insert_with(Instant::now).elapsed() > SETTLE => return Ok(()),
                SERVICE_RUNNING | SERVICE_START_PENDING => {}
                _ => return Err(self.why_stopped()),
            }
            if begin.elapsed() > PATIENCE {
                return Err(t("Der Dienst kommt nicht hoch.", "The service does not come up.").into());
            }
            std::thread::sleep(STEP);
        }
    }

    fn start_in_folder(&self) -> Result<(), String> {
        if self.status() != Status::Stopped {
            return Ok(());
        }
        let failed = |e: std::io::Error| tf("Der Server ließ sich nicht starten: {}", "The server could not be started: {}", &[&e.to_string()]);
        let null = std::process::Stdio::null;
        let mut child = std::process::Command::new(self.dir.join(SERVER_EXE))
            .arg("--background")
            .current_dir(&self.dir)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(null())
            .stdout(null())
            .stderr(null())
            .spawn()
            .map_err(failed)?;
        let until = Instant::now() + PATIENCE;
        loop {
            if instance::state(&self.dir) != instance::State::Stopped {
                return Ok(());
            }
            if child.try_wait().map_err(failed)?.is_some() {
                return Err(self.why_stopped());
            }
            if Instant::now() > until {
                return Err(t("Der Server kommt nicht hoch.", "The server does not come up.").into());
            }
            std::thread::sleep(STEP);
        }
    }

    /// Meldung nach einem gescheiterten Start, mit dem Grund aus dem Log.
    fn why_stopped(&self) -> String {
        let head = t("Der Server hat sich gleich wieder beendet.", "The server ended right away.");
        let log = read_log(&self.home.log());
        match last_start(&log) {
            "" => format!("{head} {}", tf("Mehr dazu steht in {}.", "See {} for details.", &[&self.home.log().display().to_string()])),
            why => format!("{head}\n\n{why}"),
        }
    }
}

/// Zeilen seit dem letzten Start, ohne die Hinweise auf den Start selbst.
fn last_start(log: &str) -> &str {
    let from = log.rfind("\n---- ").map_or(0, |i| i + 1);
    let rest = &log[from..];
    if rest.starts_with("---- ") { rest.split_once('\n').map_or("", |(_, r)| r).trim() } else { rest.trim() }
}

/// Das Ende eines Logs, mehr als das letzte Stück zeigt niemand an.
pub fn read_log(file: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 64 * 1024;
    let mut buf = vec![];
    let cut = std::fs::File::open(file)
        .and_then(|mut f| {
            let skip = f.metadata()?.len().saturating_sub(TAIL);
            f.seek(SeekFrom::Start(skip))?;
            f.take(TAIL).read_to_end(&mut buf)?;
            Ok(skip > 0)
        })
        .unwrap_or(false);
    let text = String::from_utf8_lossy(&buf).replace('\r', "");
    // Die erste Zeile ist angeschnitten
    if cut { text.split_once('\n').map_or(String::new(), |(_, r)| r.into()) } else { text }
}

struct Service(SC_HANDLE);

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: das Handle gehört `self` und ist danach weg.
        unsafe { CloseServiceHandle(self.0) };
    }
}

impl Service {
    fn open(access: u32) -> std::io::Result<Service> {
        // SAFETY: die Texte sind abgeschlossen; die Verbindung zum Dienstmanager darf vor dem Dienst zugehen.
        unsafe {
            let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if manager.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let s = OpenServiceW(manager, wide(SERVICE).as_ptr(), access);
            let e = std::io::Error::last_os_error();
            CloseServiceHandle(manager);
            if s.is_null() { Err(e) } else { Ok(Service(s)) }
        }
    }

    fn state(&self) -> std::io::Result<u32> {
        // SAFETY: Windows füllt die Angaben.
        unsafe {
            let mut st: SERVICE_STATUS = std::mem::zeroed();
            if QueryServiceStatus(self.0, &mut st) == 0 { Err(std::io::Error::last_os_error()) } else { Ok(st.dwCurrentState) }
        }
    }

    /// Ein schon laufender zählt als gestartet.
    fn start(&self) -> std::io::Result<()> {
        // SAFETY: das Handle lebt, Argumente gibt es keine.
        unless(unsafe { StartServiceW(self.0, 0, std::ptr::null()) }, ERROR_SERVICE_ALREADY_RUNNING)
    }

    fn stop(&self) -> std::io::Result<()> {
        // SAFETY: wie in `state`.
        unless(unsafe { ControlService(self.0, SERVICE_CONTROL_STOP, &mut std::mem::zeroed()) }, ERROR_SERVICE_NOT_ACTIVE)
    }
}

/// Ergebnis eines Aufrufs, bei dem der Fehler `fine` keiner ist.
fn unless(ok: i32, fine: u32) -> std::io::Result<()> {
    let e = std::io::Error::last_os_error();
    if ok != 0 || e.raw_os_error() == Some(fine as i32) { Ok(()) } else { Err(e) }
}

/// Exe des eingetragenen Dienstes.
fn service_exe() -> Option<PathBuf> {
    let s = Service::open(SERVICE_QUERY_CONFIG).ok()?;
    // SAFETY: Puffer und Größe gehören zusammen (u64: richtig ausgerichtet), der Text liegt darin und ist abgeschlossen.
    unsafe {
        let mut need = 0;
        QueryServiceConfigW(s.0, std::ptr::null_mut(), 0, &mut need);
        let mut buf = vec![0u64; need as usize / 8 + 1];
        let cfg = buf.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
        if QueryServiceConfigW(s.0, cfg, need, &mut need) == 0 {
            return None;
        }
        let p = (*cfg).lpBinaryPathName;
        let len = (0..).take_while(|i| *p.add(*i) != 0).count();
        exe_of(&String::from_utf16_lossy(std::slice::from_raw_parts(p, len)))
    }
}

/// Exe aus der Befehlszeile eines Dienstes.
fn exe_of(line: &str) -> Option<PathBuf> {
    let line = line.trim();
    let exe = match line.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => line.split(" --").next()?,
    };
    (!exe.is_empty()).then(|| exe.into())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("remoteject-manager-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn service_command_lines() {
        let exe = Some(PathBuf::from("C:\\Program Files\\Remoteject-Server\\remoteject-server.exe"));
        assert_eq!(exe_of("\"C:\\Program Files\\Remoteject-Server\\remoteject-server.exe\" --service"), exe);
        assert_eq!(exe_of("C:\\Program Files\\Remoteject-Server\\remoteject-server.exe --service"), exe);
        assert_eq!(exe_of(""), None);
    }

    #[test]
    fn reason_is_what_followed_the_last_start() {
        assert_eq!(last_start("---- 1 Dienst startet\nläuft\n---- 2 Dienst startet\nHINWEIS: x\nStart fehlgeschlagen: y\n"), "HINWEIS: x\nStart fehlgeschlagen: y");
        assert_eq!(last_start("---- 1 Dienst startet"), "");
        assert_eq!(last_start(""), "");
    }

    #[test]
    fn long_logs_lose_their_beginning() {
        let d = folder("log");
        let f = d.join("x.log");
        assert_eq!(read_log(&f), "");
        std::fs::write(&f, "eins\r\nzwei\r\n").unwrap();
        assert_eq!(read_log(&f), "eins\nzwei\n");
        std::fs::write(&f, "0123456789\n".repeat(10_000)).unwrap();
        let text = read_log(&f);
        assert!(text.len() < 70_000 && text.starts_with("0123456789\n"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Starten, anhalten und die Meldung nach einem gescheiterten Start, mit dem echten Server auf 127.0.0.1. Ohne die gebaute
    /// exe daneben (`cargo test -p` baut sie nicht mit) gibt es nichts zu prüfen.
    #[test]
    fn real_server_in_a_folder() {
        let built = std::env::current_exe().unwrap().ancestors().find_map(|d| Some(d.join(SERVER_EXE)).filter(|p| p.is_file()));
        let Some(exe) = built else { return eprintln!("{SERVER_EXE} ist nicht gebaut, übersprungen") };
        let d = folder("server");
        let t = Target::folder(&d);
        assert_eq!(t.status(), Status::Missing);
        std::fs::copy(exe, d.join(SERVER_EXE)).unwrap();
        assert_eq!(t.status(), Status::Stopped);
        std::fs::write(&t.home.conf, "REMOTEJECT_LISTEN=127.0.0.1:0\n").unwrap();
        t.act(Action::Stop).unwrap();
        t.act(Action::Start).unwrap();
        assert_eq!(t.status(), Status::Running);
        if !t.home.log().is_file() {
            t.act(Action::Stop).unwrap();
            let _ = std::fs::remove_dir_all(&d);
            return eprintln!("{SERVER_EXE} ist noch aus der anderen Fassung (das Log heißt anders), übersprungen");
        }
        t.act(Action::Restart).unwrap();
        assert_eq!(t.status(), Status::Running);
        assert!(remoteject_server::stored_fingerprint(&t.home.data("")).is_some());
        t.act(Action::Stop).unwrap();
        assert_eq!(t.status(), Status::Stopped);
        std::fs::write(&t.home.conf, "REMOTEJECT_LISTEN=quatsch\n").unwrap();
        let why = t.act(Action::Start).unwrap_err();
        assert!(why.contains("quatsch"), "{why}");
        assert_eq!(t.status(), Status::Stopped);
        let _ = std::fs::remove_dir_all(&d);
    }
}
