//! remoteject-server: Einstieg. Konfiguration über Umgebungsvariablen:
//!   REMOTEJECT_DATA     Datenordner (Standard: ./data, im Container /data)
//!   REMOTEJECT_LISTEN   Adresse (Standard: 0.0.0.0:8444)
//!   REMOTEJECT_TLS      auto (selbst signiert, Standard) | off (hinter Reverse-Proxy) | files
//!   REMOTEJECT_TLS_CERT  PEM-Zertifikat bei REMOTEJECT_TLS=files (Standard: cert.pem)
//!   REMOTEJECT_TLS_KEY  PEM-Schlüssel bei REMOTEJECT_TLS=files (Standard: key.pem)
//!   REMOTEJECT_INIT_TOKEN  Einrichtungscode (sonst beim ersten Start erzeugt)
//!   REMOTEJECT_HOSTNAME  Name im selbst signierten Zertifikat (Standard: remoteject)
//!   REMOTEJECT_KEEP     Anzahl der neuesten Fassungen je Datenbank, die immer bleiben (Standard 50,
//!                       dazu gestaffelt ältere; 0 = keine Fassungen)
//!   REMOTEJECT_PER_IP   gleichzeitige Verbindungen je IP-Adresse (Standard 100, nicht bei REMOTEJECT_TLS=off)
//!   REMOTEJECT_MAX_UPLOAD_MB  größte Datenbank beim Hochladen in MB (Standard 128, bis 512)
//!   REMOTEJECT_TRUSTED_PROXY  Reverse-Proxys (IP oder Netz, durch Komma getrennt), deren
//!                       X-Forwarded-For zählt
//!
//! `remoteject-server --check <datei.rdpdb>...` prüft Datenbanken, ohne zu starten.
//! `remoteject-server --otp-reset <datei.rdpdb> [konto...]` leert die OTP-Prüfung am Server (Notfall:
//! server-secret.bin verloren oder neu), bei angehaltenem Server.
//! `remoteject-server --service` (bis 1.13 `--dienst`) läuft als Windows-Dienst (nur unter Windows, siehe `mod service`),
//! die Einstellungen kommen dann aus %ProgramData%\Remoteject-Server\remoteject-server.conf.

use remoteject_server::i18n::{t, tf};

/// `remoteject-server --check <datei.rdpdb>...`: prüft Datenbanken mit den Regeln dieser Version,
/// ohne etwas zu ändern. Vor einem Server-Update auf eine Kopie der Datenbanken anwenden.
fn check(files: &[String]) -> ! {
    if files.is_empty() {
        eprintln!("{}", t("Aufruf: remoteject-server --check <datei.rdpdb> [weitere...]", "Usage: remoteject-server --check <file.rdpdb> [more...]"));
        std::process::exit(2);
    }
    let mut bad = false;
    for f in files {
        println!("== {f}");
        match remoteject_server::verify::Db::open(std::path::Path::new(f)) {
            Err(e) => {
                println!("  PROBLEM: {e}");
                bad = true;
            }
            Ok(db) => {
                let problems = remoteject_server::verify::rollout_report(&db);
                for p in &problems {
                    println!("  PROBLEM: {p}");
                }
                if problems.is_empty() {
                    println!("  OK");
                }
                bad |= !problems.is_empty();
            }
        }
    }
    std::process::exit(if bad { 1 } else { 0 })
}

/// `remoteject-server --otp-reset <datei.rdpdb> [konto...]`: leert `otp_server` der genannten Konten
/// (ohne Konto: aller). Danach prüft Remoteject den Code bei der nächsten Anmeldung selbst
/// und verpackt ihn für den aktuellen Server-Schlüssel neu.
fn otp_neu(args: &[String]) -> ! {
    let Some(file) = args.first() else {
        eprintln!(
            "{}",
            t(
                "Aufruf: remoteject-server --otp-reset <datei.rdpdb> [konto...]   (ohne Konto: alle Konten; Server vorher anhalten)",
                "Usage: remoteject-server --otp-reset <file.rdpdb> [account...]   (without an account: all accounts; stop the server first)",
            )
        );
        std::process::exit(2);
    };
    match remoteject_server::clear_server_otp(std::path::Path::new(file), &args[1..]) {
        Ok(n) => {
            println!(
                "{}",
                tf(
                    "{} Konten: OTP-Prüfung am Server zurückgesetzt. Bei der nächsten Anmeldung prüft Remoteject den Code und richtet die Prüfung am Server neu ein.",
                    "{} accounts: OTP check on the server reset. At the next sign-in Remoteject checks the code and sets up the check on the server again.",
                    &[&n.to_string()],
                )
            );
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("{}", tf("Fehler: {}", "Error: {}", &[&e]));
            std::process::exit(1);
        }
    }
}

fn main() {
    remoteject_server::i18n::set_from_env();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(|a| a == "--check").unwrap_or(false) {
        check(&args[1..]);
    }
    // Notfall: server-secret.bin verloren oder neu, OTP am Server nicht mehr prüfbar
    if args.first().is_some_and(|a| a == "--otp-reset" || a == "--otp-neu") {
        otp_neu(&args[1..]);
    }
    // Als Windows-Dienst (die system.msi trägt ihn so ein)
    #[cfg(windows)]
    if args.first().is_some_and(|a| a == "--service" || a == "--dienst") {
        service::run();
        return;
    }
    std::process::exit(serve());
}

/// Zum Anhalten von außen, sobald der Server läuft.
static STOPPER: std::sync::Mutex<Option<remoteject_server::Stopper>> = std::sync::Mutex::new(None);

/// Hält den laufenden Server an; `serve` kehrt zurück, wenn die laufenden Uploads fertig sind.
/// `false`: er läuft noch gar nicht.
fn stop_server() -> bool {
    STOPPER.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|s| s.stop()).is_some()
}

/// `docker stop` schickt SIGTERM. Als erster Prozess im Container bekäme der Server das ohne eigene
/// Behandlung gar nicht mit und würde nach der Wartezeit hart beendet.
#[cfg(unix)]
mod signals {
    fn set() -> libc::sigset_t {
        unsafe {
            let mut s: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut s);
            libc::sigaddset(&mut s, libc::SIGTERM);
            libc::sigaddset(&mut s, libc::SIGINT);
            s
        }
    }

    /// Vor dem Start der übrigen Threads: die erben die Sperre, das Signal nimmt nur `wait` an.
    pub fn block() {
        unsafe {
            libc::pthread_sigmask(libc::SIG_BLOCK, &set(), std::ptr::null_mut());
        }
    }

    /// Wartet auf das Signal. Danach wirkt ein zweites (Strg+C) wieder sofort.
    pub fn wait() -> bool {
        let mut got: libc::c_int = 0;
        unsafe {
            let ok = libc::sigwait(&set(), &mut got) == 0;
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &set(), std::ptr::null_mut());
            ok
        }
    }
}

/// Hinweis auf einen früheren Ordner, den der Server wegen seines Besitzers nicht nimmt.
fn foreign_folder(p: &std::path::Path) -> String {
    tf(
        "HINWEIS: {} bleibt unbeachtet, der Ordner oder etwas darin gehört einem fremden Konto. Sind das die bisherigen Daten: Besitzer auf die Administratoren setzen und neu starten.",
        "NOTE: {} is ignored, the folder or something in it belongs to another account. If this is your previous data: set the owner to the administrators and start again.",
        &[&p.display().to_string()],
    )
}

/// Startet den Server und kehrt erst zurück, wenn er angehalten wurde (0) oder ein Fehler ihn
/// beendet (sonst). Ausgaben über `say`: eine Konsole, die nichts annimmt, beendet ihn nicht.
fn serve() -> i32 {
    use remoteject_server::say;
    #[cfg(unix)]
    signals::block();
    for n in remoteject_server::Config::notes(remoteject_server::var).into_iter().chain(remoteject_server::former_names(std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()))) {
        say(&tf("HINWEIS: {}", "NOTE: {}", &[&n]));
    }
    let mut cfg = remoteject_server::Config::from_env();
    // Benutzer-MSI unter neuem Namen: die Daten liegen noch im früheren Ordner daneben
    if let Some((former, _)) = remoteject_server::edition::FORMER.filter(|_| cfg.data_dir == std::path::Path::new("data") && !cfg.data_dir.exists()) {
        let folder = std::path::Path::new("..").join(former);
        let old = folder.join("data");
        if old.is_dir() {
            if [&folder, &old].into_iter().all(|p| remoteject_server::owner::trusted(p)) {
                cfg.data_dir = old;
            } else {
                say(&foreign_folder(&old));
            }
        }
    }
    let data_dir = cfg.data_dir.clone();
    // Ohne Schreibrecht im Datenordner läuft nichts: lieber laut abbrechen als still scheitern.
    let probe = data_dir.join(".write-test");
    if let Err(e) = std::fs::create_dir_all(&data_dir).and_then(|_| std::fs::write(&probe, b"ok")) {
        say(&tf("FEHLER: Datenordner {} ist nicht beschreibbar ({}).", "ERROR: The data folder {} is not writable ({}).", &[&data_dir.display().to_string(), &e.to_string()]));
        if cfg!(unix) {
            say(t(
                "Bei Docker mit eigenem Ordner auf dem Host: dem Benutzer des Containers (uid 10001) gehören lassen, etwa sudo chown -R 10001:10001 <ordner>",
                "For Docker with your own folder on the host: it has to belong to the user of the container (uid 10001), for example sudo chown -R 10001:10001 <folder>",
            ));
        }
        return 1;
    }
    let _ = std::fs::remove_file(&probe);
    let from_env = remoteject_server::var("REMOTEJECT_INIT_TOKEN").is_some();
    let file = data_dir.join(remoteject_server::edition::SETUP_FILE);
    // Den Einrichtungscode nur beim ersten Start ins Log schreiben (Logs werden oft gesammelt)
    let token_new = !from_env && !file.exists();
    cfg.init_token = match remoteject_server::init_token(&data_dir) {
        Ok(t) => t,
        Err(e) => {
            say(&tf("Start fehlgeschlagen: {}", "Startup failed: {}", &[&e]));
            return 1;
        }
    };
    let init_token = cfg.init_token.clone();
    let updates = remoteject_server::client::note(cfg.client_dir.as_deref());
    match remoteject_server::start_with(cfg, remoteject_server::Config::max_upload(remoteject_server::var)) {
        Ok(h) => {
            *STOPPER.lock().unwrap_or_else(|p| p.into_inner()) = Some(h.stopper());
            #[cfg(unix)]
            std::thread::spawn(|| {
                if signals::wait() {
                    say(t("Server wird beendet", "Server is shutting down"));
                    stop_server();
                }
            });
            let proto = if h.fingerprint.is_some() { "HTTPS" } else { "HTTP" };
            say(&tf("remoteject-server {} läuft auf {} ({})", "remoteject-server {} is running on {} ({})", &[env!("CARGO_PKG_VERSION"), &h.addr.to_string(), proto]));
            if let Some(fp) = &h.fingerprint {
                say(&tf("Zertifikat-Fingerabdruck: {}", "Certificate fingerprint: {}", &[fp]));
            }
            if from_env {
                // Der Code aus der Umgebung gilt; eine alte Datei wird nicht benutzt
                say(t("Einrichtungscode: aus REMOTEJECT_INIT_TOKEN", "Setup code: from REMOTEJECT_INIT_TOKEN"));
                if file.exists() {
                    say(&tf("  {} wird nicht benutzt (alter Code) und kann gelöscht werden.", "  {} is not used (old code) and can be deleted.", &[&file.display().to_string()]));
                }
            } else if token_new {
                say(&tf("Einrichtungscode (zum Anlegen/Hochladen von Datenbanken): {}", "Setup code (for creating/uploading databases): {}", &[&init_token]));
                say(&tf("  steht auch in {}", "  also stored in {}", &[&file.display().to_string()]));
            } else {
                say(&tf("Einrichtungscode: steht in {}", "Setup code: stored in {}", &[&file.display().to_string()]));
            }
            say(&tf("Datenordner: {}", "Data folder: {}", &[&data_dir.display().to_string()]));
            say(&updates);
            if h.wait() {
                0
            } else {
                say(t("FEHLER: Der Server nimmt keine Anfragen mehr an.", "ERROR: The server no longer accepts requests."));
                1
            }
        }
        Err(e) => {
            say(&tf("Start fehlgeschlagen: {}", "Startup failed: {}", &[&e]));
            1
        }
    }
}

/// Windows-Dienst "RemotejectServer". Alles liegt unter %ProgramData%\Remoteject-Server:
/// remoteject-server.conf (Einstellungen), data\ (Datenbanken), `SERVICE_LOG` (Startmeldungen).
#[cfg(windows)]
mod service {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicPtr, Ordering};

    use remoteject_server::{conf, edition, i18n, say};

    use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR};
    use windows_sys::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    use windows_sys::Win32::System::Services::*;

    const NAME: &str = "RemotejectServer";
    /// Ordner unter %ProgramData% und die Einstellungen darin
    const FOLDER: (&str, &str) = ("Remoteject-Server", "remoteject-server.conf");
    /// Ab dieser Größe wird `SERVICE_LOG` beim Start zu <Name>.1 (die vorige fällt weg)
    const LOG_ROTATE: u64 = 1024 * 1024;

    static HANDLE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn conf_template() -> &'static str {
        i18n::t(CONF_DE, CONF_EN)
    }

    const CONF_DE: &str = "# Einstellungen des Remoteject-Server-Dienstes, eine je Zeile (NAME=Wert), # schaltet ab.
# Nach einer Änderung den Dienst neu starten (als Administrator):
#   Restart-Service RemotejectServer
# Relative Pfade gelten ab diesem Ordner. Startmeldungen und Fehler stehen in dienst.log,
# Datenbanken und Einrichtungscode im Unterordner data.

# Adresse und Port
#REMOTEJECT_LISTEN=0.0.0.0:8444

# TLS: auto (selbst signiert), files (eigenes Zertifikat, siehe unten) oder off (nur hinter
# einem Reverse-Proxy, der selbst HTTPS macht)
#REMOTEJECT_TLS=auto
# Name im selbst signierten Zertifikat (unter dem die PCs den Server erreichen)
#REMOTEJECT_HOSTNAME=remoteject.example.com
# Bei REMOTEJECT_TLS=files: Zertifikat und Schlüssel im PEM-Format
#REMOTEJECT_TLS_CERT=cert.pem
#REMOTEJECT_TLS_KEY=key.pem

# Neueste Fassungen je Datenbank, die immer bleiben. Dazu kommen je Tag die letzte der vergangenen
# 30 Tage und je Woche die letzte des vergangenen Jahres. 0 hebt keine Fassungen auf.
#REMOTEJECT_KEEP=50

# Gleichzeitige Verbindungen je IP-Adresse (1 bis 1000). Mehr braucht es, wenn sehr viele Benutzer
# über dieselbe Adresse kommen (Terminalserver, Standort hinter NAT). Gilt nicht bei REMOTEJECT_TLS=off.
#REMOTEJECT_PER_IP=100

# Größte Datenbank beim Hochladen in MB (1 bis 512). Eine vorhandene darf immer auf das Doppelte wachsen.
#REMOTEJECT_MAX_UPLOAD_MB=128

# Fester Einrichtungscode statt eines erzeugten (sonst steht er in data\\einrichtungscode.txt)
#REMOTEJECT_INIT_TOKEN=

# Datenordner (Standard: data in diesem Ordner)
#REMOTEJECT_DATA=data

# Reverse-Proxy: nur von diesen Adressen (IP oder Netz, etwa 10.0.0.5 oder 172.16.0.0/12,
# mehrere durch Komma) zählt X-Forwarded-For für die Begrenzung der Anmeldeversuche
#REMOTEJECT_TRUSTED_PROXY=

# Sprache von Log und Meldungen: de oder en
#REMOTEJECT_LANG=de
";

    const CONF_EN: &str = "# Settings of the Remoteject server service, one per line (NAME=value), # turns a line off.
# Restart the service after a change (as administrator):
#   Restart-Service RemotejectServer
# Relative paths start at this folder. Startup messages and errors are in service.log,
# databases and the setup code in the subfolder data.

# Address and port
#REMOTEJECT_LISTEN=0.0.0.0:8444

# TLS: auto (self-signed), files (your own certificate, see below) or off (only behind
# a reverse proxy that does HTTPS itself)
#REMOTEJECT_TLS=auto
# Name in the self-signed certificate (the one the PCs use to reach the server)
#REMOTEJECT_HOSTNAME=remoteject.example.com
# With REMOTEJECT_TLS=files: certificate and key in PEM format
#REMOTEJECT_TLS_CERT=cert.pem
#REMOTEJECT_TLS_KEY=key.pem

# Latest versions of each database that are always kept. On top of that the last one of each day
# for 30 days and the last one of each week for a year. 0 keeps no versions.
#REMOTEJECT_KEEP=50

# Simultaneous connections per IP address (1 to 1000). More is only needed when a lot of users
# share one address (terminal server, site behind NAT). Does not apply with REMOTEJECT_TLS=off.
#REMOTEJECT_PER_IP=100

# Largest database that can be uploaded, in MB (1 to 512). An existing one can always grow to twice its size.
#REMOTEJECT_MAX_UPLOAD_MB=128

# Fixed setup code instead of a generated one (that one is in data\\setup-code.txt)
#REMOTEJECT_INIT_TOKEN=

# Data folder (default: data in this folder)
#REMOTEJECT_DATA=data

# Reverse proxy: X-Forwarded-For only counts from these addresses (IP or network, such as 10.0.0.5
# or 172.16.0.0/12, several separated by commas) when limiting sign-in attempts
#REMOTEJECT_TRUSTED_PROXY=

# Language of the log and the messages: de or en
#REMOTEJECT_LANG=en
";

    /// Ordner und Einstellungsdatei unter `program_data`. Wo unter dem früheren Namen Einstellungen oder Datenbanken
    /// liegen und unter dem heutigen noch nicht, bleibt der Dienst dort, wenn `trusted` für alles davon gilt.
    /// Dazu der frühere Ordner, wenn er deshalb nicht zählt.
    fn base_in(program_data: &Path, former: Option<(&str, &str)>, trusted: impl Fn(&Path) -> bool) -> ((PathBuf, PathBuf), Option<PathBuf>) {
        let at = |(dir, conf): (&str, &str)| (program_data.join(dir), program_data.join(dir).join(conf));
        let used = |p: &(PathBuf, PathBuf)| p.1.is_file() || p.0.join("data").is_dir();
        let now = at(FOLDER);
        let Some(old) = former.map(at).filter(|old| used(old) && !used(&now)) else { return (now, None) };
        if [&old.0, &old.1, &old.0.join("data")].into_iter().filter(|p| !matches!(p.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)).all(|p| trusted(p)) {
            (old, None)
        } else {
            (now, Some(old.0))
        }
    }

    fn base() -> ((PathBuf, PathBuf), Option<PathBuf>) {
        let program_data = PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into()));
        base_in(&program_data, edition::FORMER, remoteject_server::owner::trusted)
    }

    /// Zeile mit Zeit in `SERVICE_LOG`.
    fn mark(what: &str) {
        say(&format!("---- {} {what}", jiff::Zoned::now().strftime("%Y-%m-%d %H:%M:%S")));
    }

    /// Ordner, Einstellungen und Ausgabe für den Dienstbetrieb vorbereiten. Eine Einstellungsdatei,
    /// die sich nicht lesen lässt, ist ein Fehler: mit Standardwerten liefe der Server etwa mit
    /// einem anderen Datenordner und ohne die Datenbanken.
    fn prepare(base: &Path, conf: &Path) -> Result<(), String> {
        let _ = std::fs::create_dir_all(base);
        let _ = std::env::set_current_dir(base);
        // Ein Dienst hat keine Konsole: Startmeldungen und Fehler in `SERVICE_LOG`
        let log = base.join(edition::SERVICE_LOG);
        if std::fs::metadata(&log).is_ok_and(|m| m.len() > LOG_ROTATE) {
            let _ = std::fs::rename(&log, base.join(format!("{}.1", edition::SERVICE_LOG)));
        }
        if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
            use std::os::windows::io::IntoRawHandle;
            let h = f.into_raw_handle();
            unsafe {
                SetStdHandle(STD_OUTPUT_HANDLE, h);
                SetStdHandle(STD_ERROR_HANDLE, h);
            }
        }
        remoteject_server::ECHO_LOG.store(false, Ordering::Relaxed);
        mark(i18n::t("Dienst startet", "Service is starting"));
        no_foreign(&[conf, &base.join("data")], remoteject_server::owner::trusted)?;
        for (k, v) in settings(conf)? {
            std::env::set_var(k, v);
        }
        i18n::set_from_env();
        if remoteject_server::var("REMOTEJECT_DATA").is_none() {
            std::env::set_var("REMOTEJECT_DATA", base.join("data"));
        }
        Ok(())
    }

    /// Vor der ersten Installation kann jedes Konto am PC den Ordner anlegen. Die MSI dichtet ihn ab, was darin lag,
    /// gehört aber weiter dem, der es angelegt hat.
    fn no_foreign(paths: &[&Path], trusted: impl Fn(&Path) -> bool) -> Result<(), String> {
        let there = |p: &&&Path| !matches!(p.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
        match paths.iter().filter(there).find(|p| !trusted(p)) {
            Some(p) => Err(i18n::tf(
                "{} gehört einem fremden Konto. Stimmt der Inhalt, als Administrator ausführen: icacls \"{}\" /setowner *S-1-5-32-544 /T, sonst löschen. Danach den Dienst starten.",
                "{} belongs to another account. If its content is right, run as administrator: icacls \"{}\" /setowner *S-1-5-32-544 /T, otherwise delete it. Then start the service.",
                &[&p.display().to_string(), &p.display().to_string()],
            )),
            None => Ok(()),
        }
    }

    /// Einstellungen aus `file`; fehlt die Datei, wird sie mit der Vorlage angelegt.
    fn settings(file: &Path) -> Result<Vec<(String, String)>, String> {
        let bytes = match std::fs::read(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Err(e) = std::fs::write(file, conf_template().replace('\n', "\r\n")) {
                    say(&i18n::tf("HINWEIS: {} lässt sich nicht anlegen: {}", "NOTE: {} cannot be created: {}", &[&file.display().to_string(), &e.to_string()]));
                }
                return Ok(vec![]);
            }
            r => r.map_err(|e| i18n::tf("{} lässt sich nicht lesen: {}", "{} cannot be read: {}", &[&file.display().to_string(), &e.to_string()]))?,
        };
        let text = conf::decode(&bytes)
            .map_err(|e| i18n::tf("{} lässt sich nicht lesen ({}). Bitte als UTF-8 speichern.", "{} cannot be read ({}). Please save it as UTF-8.", &[&file.display().to_string(), &e]))?;
        let (vars, ignored) = conf::parse(&text);
        for n in ignored {
            say(&i18n::tf(
                "HINWEIS: {} Zeile {} zählt nicht (erwartet REMOTEJECT_NAME=Wert).",
                "NOTE: {} line {} is ignored (expected REMOTEJECT_NAME=value).",
                &[&file.display().to_string(), &n.to_string()],
            ));
        }
        Ok(vars)
    }

    fn report(state: u32, exit: u32) {
        let h = HANDLE.load(Ordering::SeqCst);
        if h.is_null() {
            return;
        }
        let st = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
            dwWin32ExitCode: if exit == 0 { NO_ERROR } else { ERROR_SERVICE_SPECIFIC_ERROR },
            dwServiceSpecificExitCode: exit,
            dwCheckPoint: 0,
            // Beim Anhalten laufen begonnene Uploads noch zu Ende
            dwWaitHint: if state == SERVICE_STOP_PENDING { remoteject_server::STOP_LIMIT.as_millis() as u32 + 5000 } else { 0 },
        };
        unsafe {
            SetServiceStatus(h, &st);
        }
    }

    unsafe extern "system" fn handler(ctrl: u32, _event: u32, _data: *mut c_void, _ctx: *mut c_void) -> u32 {
        match ctrl {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                mark(i18n::t("Dienst wird beendet", "Service is shutting down"));
                report(SERVICE_STOP_PENDING, 0);
                // Den Rest macht `service_main`, sobald `serve` zurückkehrt
                if !super::stop_server() {
                    report(SERVICE_STOPPED, 0);
                    std::process::exit(0);
                }
                NO_ERROR
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR,
            _ => ERROR_CALL_NOT_IMPLEMENTED,
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut windows_sys::core::PWSTR) {
        let name = wide(NAME);
        let h = RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(handler), std::ptr::null());
        HANDLE.store(h, Ordering::SeqCst);
        let ((base, conf), ignored) = base();
        let ready = prepare(&base, &conf);
        if let Some(p) = ignored {
            say(&super::foreign_folder(&p));
        }
        report(SERVICE_RUNNING, 0);
        let code = match ready {
            Ok(()) => super::serve(),
            Err(e) => {
                say(&i18n::tf("Start fehlgeschlagen: {}", "Startup failed: {}", &[&e]));
                1
            }
        };
        report(SERVICE_STOPPED, code as u32);
    }

    pub fn run() {
        let mut name = wide(NAME);
        let table = [
            SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
            SERVICE_TABLE_ENTRYW { lpServiceName: std::ptr::null_mut(), lpServiceProc: None },
        ];
        if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
            eprintln!("{}", i18n::t("--service ist nur für den Start als Windows-Dienst gedacht (die system.msi richtet ihn ein).", "--service is only meant for the start as a Windows service (the system.msi sets it up)."));
            std::process::exit(2);
        }
    }

    #[cfg(test)]
    mod tests {
        /// Die MSI legt Dienst und Ordner unter den Namen an, unter denen der Dienst sie erwartet. Ein Server mit Daten
        /// unter dem früheren Namen bleibt dort, bis es im neuen Ordner Einstellungen oder Datenbanken gibt.
        #[test]
        fn data_stays_where_it_was() {
            let wxs = include_str!("../../installer/remoteject-server.wxs");
            assert!(wxs.contains(&format!(r#"<Directory Id="DATAFOLDER" Name="{}">"#, super::FOLDER.0)));
            assert!(wxs.contains(&format!(r#"Name="{}" DisplayName="#, super::NAME)));
            let root = std::env::temp_dir().join(format!("remoteject-server-base-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let former = Some(("Frueher", "frueher.conf"));
            let new = (root.join("Remoteject-Server"), root.join("Remoteject-Server").join("remoteject-server.conf"));
            let old = (root.join("Frueher"), root.join("Frueher").join("frueher.conf"));
            // die MSI hat den neuen Ordner schon angelegt, leer
            std::fs::create_dir_all(&new.0).unwrap();
            assert_eq!(super::base_in(&root, former, |_| true), (new.clone(), None));
            std::fs::create_dir_all(old.0.join("data")).unwrap();
            assert_eq!(super::base_in(&root, former, |_| true), (old.clone(), None));
            assert_eq!(super::base_in(&root, former, remoteject_server::owner::trusted), (old.clone(), None), "eigener Ordner");
            // Untergeschoben: der Ordner oder etwas darin gehört jemand anderem
            for foreign in [old.0.clone(), old.0.join("data")] {
                assert_eq!(super::base_in(&root, former, |p| p != foreign), (new.clone(), Some(old.0.clone())));
            }
            assert_eq!(super::base_in(&root, None, |_| true), (new.clone(), None));
            std::fs::write(&new.1, "").unwrap();
            assert_eq!(super::base_in(&root, former, |_| true), (new, None));
            let _ = std::fs::remove_dir_all(&root);
        }

        /// Eine fehlende Datei entsteht aus der Vorlage (alles abgeschaltet), eine unlesbare hält
        /// den Start an, statt still mit Standardwerten zu laufen.
        #[test]
        fn foreign_files_stop_the_service() {
            let d = std::env::temp_dir().join(format!("remoteject-server-foreign-{}", std::process::id()));
            std::fs::create_dir_all(d.join("data")).unwrap();
            let (conf, data) = (d.join("x.conf"), d.join("data"));
            let own = remoteject_server::owner::trusted;
            assert_eq!(super::no_foreign(&[&conf, &data], own), Ok(()), "fehlende Datei, eigener Ordner");
            assert!(super::no_foreign(&[&conf, &data], |p| p != data).unwrap_err().contains("icacls"));
            assert_eq!(super::no_foreign(&[&conf, &data], |p| p != conf), Ok(()), "was fehlt, legt der Dienst an");
            std::fs::write(&conf, "").unwrap();
            assert!(super::no_foreign(&[&conf, &data], |p| p != conf).unwrap_err().starts_with(&conf.display().to_string()));
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn settings_file() {
            let f = std::env::temp_dir().join(format!("remoteject-server-conf-{}.conf", std::process::id()));
            let _ = std::fs::remove_file(&f);
            assert_eq!(super::settings(&f), Ok(vec![]));
            assert_eq!(super::settings(&f), Ok(vec![]), "Vorlage");
            let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
            std::fs::write(&f, utf16("\u{feff}REMOTEJECT_KEEP=7\r\n")).unwrap();
            assert_eq!(super::settings(&f), Ok(vec![("REMOTEJECT_KEEP".to_string(), "7".to_string())]));
            std::fs::write(&f, utf16("REMOTEJECT_KEEP=7\r\n")).unwrap();
            assert!(super::settings(&f).unwrap_err().contains("UTF-8"));
            let _ = std::fs::remove_file(&f);
        }
    }
}
