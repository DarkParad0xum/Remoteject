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
//! Ohne Dienst liest er sie unter Windows aus der gleichen Datei neben der exe, Umgebungsvariablen gehen vor. `--background`
//! schreibt die Ausgaben dabei ins Log statt auf die Konsole. Beides steuert die Verwaltung (`manager`).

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
    #[cfg(windows)]
    std::process::exit(serve_in_folder(args.first().is_some_and(|a| a == "--background")));
    #[cfg(not(windows))]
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
    if cfg.data_dir == std::path::Path::new("data") && !cfg.data_dir.exists() {
        match remoteject_server::home::former_data(std::path::Path::new("..")) {
            Some(Ok(old)) => cfg.data_dir = old,
            Some(Err(old)) => say(&foreign_folder(&old)),
            None => {}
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

/// Ab dieser Größe wird das Log mit den Startmeldungen beim Start zu <Name>.1 (das vorige fällt weg)
#[cfg(windows)]
const LOG_ROTATE: u64 = 1024 * 1024;

/// Startmeldungen und Fehler ab jetzt nach `file`: ein Dienst hat keine Konsole, ein Server im Hintergrund auch nicht.
#[cfg(windows)]
fn log_to(file: &std::path::Path) {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    if std::fs::metadata(file).is_ok_and(|m| m.len() > LOG_ROTATE) {
        let _ = std::fs::rename(file, format!("{}.1", file.display()));
    }
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let h = f.into_raw_handle();
        unsafe {
            SetStdHandle(STD_OUTPUT_HANDLE, h);
            SetStdHandle(STD_ERROR_HANDLE, h);
        }
    }
    remoteject_server::ECHO_LOG.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// Zeile mit Zeit in diesem Log.
#[cfg(windows)]
fn mark(what: &str) {
    remoteject_server::say(&format!("---- {} {what}", jiff::Zoned::now().strftime("%Y-%m-%d %H:%M:%S")));
}

/// Gelesene Einstellungen setzen, Hinweise dazu ausgeben.
#[cfg(windows)]
fn take((vars, notes): (Vec<(String, String)>, Vec<String>)) {
    for (k, v) in vars {
        std::env::set_var(k, v);
    }
    remoteject_server::i18n::set_from_env();
    for n in notes {
        remoteject_server::say(&tf("HINWEIS: {}", "NOTE: {}", &[&n]));
    }
}

/// Server ohne Dienst (portabel, Benutzer-MSI). `background`: von der Verwaltung ohne Konsolenfenster gestartet. Sie erkennt ihn an
/// `instance` und hält ihn darüber an, auch einen im Konsolenfenster.
#[cfg(windows)]
fn serve_in_folder(background: bool) -> i32 {
    use remoteject_server::{home::Home, instance};
    let Some(folder) = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.to_path_buf())) else { return serve() };
    let home = Home::beside(&folder);
    if background {
        log_to(&home.log());
        mark(t("Server startet", "Server is starting"));
    }
    match home.settings_below(|k| remoteject_server::var(k).is_some()) {
        Ok(read) => take(read),
        Err(e) => {
            remoteject_server::say(&tf("Start fehlgeschlagen: {}", "Startup failed: {}", &[&e]));
            return 1;
        }
    }
    // Von woanders gestartet und dort liegen keine Daten: dann die neben der exe, wie es die Verwaltung zeigt
    let elsewhere = std::env::current_dir().and_then(|d| d.canonicalize()).ok() != folder.canonicalize().ok();
    if elsewhere && remoteject_server::var("REMOTEJECT_DATA").is_none() && !std::path::Path::new("data").exists() {
        std::env::set_var("REMOTEJECT_DATA", home.data(""));
    }
    std::thread::spawn(move || {
        // Erst wenn er Verbindungen annimmt, gilt er als gestartet
        while STOPPER.lock().unwrap_or_else(|p| p.into_inner()).is_none() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let Some(running) = instance::announce(&folder) else {
            return remoteject_server::say(&tf(
                "HINWEIS: Aus {} läuft schon ein Server, die Verwaltung kann diesen hier nicht anhalten.",
                "NOTE: A server from {} is already running, the manager cannot stop this one.",
                &[&folder.display().to_string()],
            ));
        };
        running.wait();
        mark(t("Server wird beendet", "Server is shutting down"));
        stop_server();
        // Bis zum Ende des Prozesses offen: solange zählt der Server als laufend
        std::mem::forget(running);
    });
    serve()
}

/// Windows-Dienst "RemotejectServer". Alles liegt unter %ProgramData%\Remoteject-Server:
/// remoteject-server.conf (Einstellungen), data\ (Datenbanken), `edition::SERVICE_LOG` (Startmeldungen), siehe `home`.
#[cfg(windows)]
mod service {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicPtr, Ordering};

    use remoteject_server::home::{self, Home};
    use remoteject_server::{i18n, say};

    use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR};
    use windows_sys::Win32::System::Services::*;

    static HANDLE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Ordner, Einstellungen und Ausgabe für den Dienstbetrieb vorbereiten. Eine Einstellungsdatei,
    /// die sich nicht lesen lässt, ist ein Fehler: mit Standardwerten liefe der Server etwa mit
    /// einem anderen Datenordner und ohne die Datenbanken.
    fn prepare(home: &Home) -> Result<(), String> {
        let _ = std::fs::create_dir_all(&home.folder);
        let _ = std::env::set_current_dir(&home.folder);
        super::log_to(&home.log());
        super::mark(i18n::t("Dienst startet", "Service is starting"));
        let data = home.folder.join("data");
        home.check_owner()?;
        if !home.conf.exists() {
            if let Err(e) = std::fs::write(&home.conf, home.template()) {
                say(&i18n::tf("HINWEIS: {} lässt sich nicht anlegen: {}", "NOTE: {} cannot be created: {}", &[&home.conf.display().to_string(), &e.to_string()]));
            }
        }
        super::take(home.settings()?);
        if remoteject_server::var("REMOTEJECT_DATA").is_none() {
            std::env::set_var("REMOTEJECT_DATA", data);
        }
        Ok(())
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
                super::mark(i18n::t("Dienst wird beendet", "Service is shutting down"));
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
        let name = wide(home::SERVICE);
        let h = RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(handler), std::ptr::null());
        HANDLE.store(h, Ordering::SeqCst);
        let (home, ignored) = Home::service();
        let ready = prepare(&home);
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
        let mut name = wide(home::SERVICE);
        let table = [
            SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
            SERVICE_TABLE_ENTRYW { lpServiceName: std::ptr::null_mut(), lpServiceProc: None },
        ];
        if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
            eprintln!("{}", i18n::t("--service ist nur für den Start als Windows-Dienst gedacht (die system.msi richtet ihn ein).", "--service is only meant for the start as a Windows service (the system.msi sets it up)."));
            std::process::exit(2);
        }
    }
}
