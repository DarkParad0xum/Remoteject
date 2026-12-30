//! Hilfen für Tests: Programm auf einer Datenbank `.rdpdb` im Testordner.

use crate::app::App;
use std::path::Path;

/// Dateiname, Konto und Kennwort der Testdatenbank
pub const FILE: &str = "test.rdpdb";
pub const USER: &str = "admin";
pub const PASSWORD: &str = "pw-test-1";
/// Unterordner des Testordners für `remember.json`, getrennt vom Datenordner
pub const REMEMBER_DIR: &str = "lokal";

/// Legt im Testordner `test.rdpdb` an (Konto `admin`, Kennwort `PASSWORD`, minimale KDF), trägt sie
/// als einzige Datenbank in `databases.json` ein und gibt das daran angemeldete Programm zurück.
/// Setzt `REMOTEJECT_DATA` auf `dir` und `REMOTEJECT_REMEMBER_DIR` auf `<dir>\lokal` (`REMEMBER_DIR`, nie
/// das echte `%LOCALAPPDATA%`): der Aufrufer hält dafür `winutil::TEST_DATA_DIR`.
pub fn open_app(dir: &Path) -> App {
    std::env::set_var("REMOTEJECT_DATA", dir);
    std::env::set_var("REMOTEJECT_REMEMBER_DIR", dir.join(REMEMBER_DIR));
    let path = dir.join(FILE);
    let pw = crate::dbfile::file::Login { password: PASSWORD.into(), keyfile: None, ..Default::default() };
    drop(crate::dbfile::file::DbFile::create(&path, "Test", USER, "Admin", &pw, crate::dbfile::crypto::KdfParams::minimum()).expect("Testdatenbank anlegen"));
    let mut reg = crate::dbreg::Registry::default();
    reg.add(&path, "Test", USER, "", dir);
    reg.save(dir).expect("databases.json schreiben");
    let mut app = App::new(&egui::Context::default(), None);
    login(&mut app);
    app
}

/// Demo-Datenbank wie für Fotos (`App::demo_as`), angemeldet als `user` (`None`: Administrator),
/// Datenordner `<Temp>\rdpm-<tag>-<Prozess>-<Konto>`. Die Sperre steht vorn und fällt erst nach
/// der App weg.
pub fn demo_app(tag: &str, user: Option<&str>) -> (std::sync::MutexGuard<'static, ()>, App) {
    let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("rdpm-{tag}-{}-{}", std::process::id(), user.unwrap_or("admin")));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("REMOTEJECT_DATA", &dir);
    std::env::set_var("REMOTEJECT_REMEMBER_DIR", dir.join(REMEMBER_DIR));
    let app = App::demo_as(&egui::Context::default(), dir.join("demo.png"), user);
    assert!(app.db_ready(), "Demo offen");
    (g, app)
}

/// Der geschützte Team-Ordner der Demo (`seed_demo`), wie ihn das angemeldete Konto sieht (nicht
/// der persönliche Bereich, auch er ist geschützt).
pub fn demo_protected(app: &App) -> Option<crate::model::Folder> {
    app.folders.iter().find(|f| app.is_protected(&f.id) && !app.in_personal(&f.id)).cloned()
}

/// Einrichtungscode und Name der Datenbank des Testservers
pub const INIT: &str = "einrichtung-test";
pub const SERVER_DB: &str = "team";

/// Remoteject-Server im selben Prozess mit der Datenbank `team` (Konto `admin`, Kennwort `PASSWORD`),
/// Daten unter `<dir>\srv`. Mit `tls` selbst signiert, sonst HTTP. Hält beim Verwerfen an.
pub struct TestServer {
    pub dir: std::path::PathBuf,
    handle: Option<remoteject_server::Handle>,
    pub port: u16,
    tls: bool,
    /// Fingerabdruck des Zertifikats, leer ohne TLS
    pub fp: String,
}

impl TestServer {
    fn run(dir: &Path, listen: &str, tls: bool) -> remoteject_server::Handle {
        // Die Tests vergleichen seine deutschen Texte, die öffentliche Fassung beginnt mit Englisch
        remoteject_server::i18n::set_english(false);
        remoteject_server::start(remoteject_server::Config {
            data_dir: dir.join("srv"),
            listen: listen.into(),
            tls: if tls { remoteject_server::Tls::Auto } else { remoteject_server::Tls::Off },
            init_token: INIT.into(),
            keep_versions: 5,
            per_ip: remoteject_server::DEFAULT_PER_IP,
            hostname: "rdpm".into(),
            trusted_proxy: vec![],
            client_dir: Some(dir.join("client")),
        })
        .expect("Server starten")
    }

    pub fn start(dir: &Path, tls: bool) -> TestServer {
        let handle = Self::run(dir, "127.0.0.1:0", tls);
        let fp = handle.fingerprint.clone().unwrap_or_default();
        let s = TestServer { dir: dir.to_path_buf(), port: handle.addr.port(), handle: Some(handle), tls, fp };
        let p = dir.join("hochladen.rdpdb");
        let pw = crate::dbfile::file::Login { password: PASSWORD.into(), keyfile: None, ..Default::default() };
        drop(crate::dbfile::file::DbFile::create(&p, "Team", USER, "Admin", &pw, crate::dbfile::crypto::KdfParams::minimum()).expect("Datenbank anlegen"));
        crate::server::client::HttpRemote::upload_new(&s.target(), &s.fp, INIT, &p, false).expect("hochladen");
        let _ = std::fs::remove_file(&p);
        s
    }

    pub fn target(&self) -> crate::server::client::ServerTarget {
        crate::server::client::ServerTarget::parse(&self.url()).unwrap()
    }

    pub fn url(&self) -> String {
        format!("{}://127.0.0.1:{}/db/{SERVER_DB}", if self.tls { "https" } else { "http" }, self.port)
    }

    /// Datei der Datenbank am Server
    pub fn srv_file(&self) -> std::path::PathBuf {
        self.dir.join("srv").join(format!("{SERVER_DB}.rdpdb"))
    }

    pub fn stop(&mut self) {
        self.handle.take().expect("Server läuft").stop();
    }

    /// Ein Anhalten zum Mitnehmen, etwa in `RemoteOps::set_before_upload`: der Server hält erst,
    /// wenn es aufgerufen wird.
    pub fn stopper(&mut self) -> impl FnOnce() + Send + 'static {
        let h = self.handle.take().expect("Server läuft");
        move || h.stop()
    }

    pub fn restart(&mut self) {
        self.handle = Some(Self::run(&self.dir, &format!("127.0.0.1:{}", self.port), self.tls));
    }

    /// Ein zweiter PC (eigener Datenordner unter `dir`) speichert eine Verbindung `name` am Server.
    pub fn add_connection(&self, name: &str) {
        let mut c = crate::model::Connection::new(crate::model::ROOT_FOLDER, crate::model::Protocol::Rdp);
        c.name = name.into();
        crate::store::Store::save_connection(&self.other_pc(), &c).expect("speichern");
    }

    /// Ein zweiter PC, angemeldet als dasselbe Konto. Er teilt sich am Server die Sperre mit dem
    /// ersten, also nur nutzen, solange dieser nicht sperrt.
    pub fn other_pc(&self) -> crate::server::remote::RemoteStore {
        let data = self.dir.join(format!("pc-{}", uuid::Uuid::new_v4()));
        let login = crate::dbfile::file::Login { password: PASSWORD.into(), keyfile: None, ..Default::default() };
        let crate::server::remote::Opened::Online(s, _) = crate::server::remote::RemoteStore::open(self.target(), &self.fp, USER, crate::server::client::Secret::Login(login), crate::server::client::OtpInput::default(), &data) else {
            panic!("zweiter PC nicht online");
        };
        s
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.stop();
        }
    }
}

/// Wartet, bis die Anmeldung im Hintergrund fertig ist, und übernimmt ihr Ergebnis.
pub fn wait_login(app: &mut App) {
    let t0 = std::time::Instant::now();
    while app.login_pending.is_some() {
        assert!(t0.elapsed() < std::time::Duration::from_secs(30), "Anmeldung hängt");
        std::thread::sleep(std::time::Duration::from_millis(20));
        app.poll_login();
    }
    settle(app);
}

/// Führt die Warteschlange des Speicherns zu Ende (höchstens 20 s), wie es sonst Bild für Bild geschieht.
pub fn settle(app: &mut App) {
    let t0 = std::time::Instant::now();
    loop {
        app.pump_saves();
        if !app.saving_busy() {
            return;
        }
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "Speichern hängt");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Auf dem Anmeldebildschirm das Kennwort der Testdatenbank eingeben und ohne Thread anmelden.
pub fn login(app: &mut App) {
    app.login.as_mut().expect("Anmeldebildschirm").password = PASSWORD.into();
    app.login_submit_blocking();
    assert!(app.db_ready(), "angemeldet: {:?}", app.login.as_ref().and_then(|l| l.error.clone()));
}
