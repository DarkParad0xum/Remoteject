//! RustDesk-Adressbuch im Verbindungsbaum: Einstellungen je Konto (`Prefs::rustdesk`), Abruf im
//! Hintergrund (`api`), Start des installierten RustDesk-Clients, Zeilen im Baum (`tree`).
//! Geräte und ihre Kennwörter stehen nur im Speicher, nie in der Datenbank oder auf der Platte; im
//! Logbuch steht nur, welches Gerät (Name, ID) verbunden wurde.

pub mod add;
pub mod api;
pub mod select;
pub mod tree;

use crate::app::App;
use crate::i18n::{t, tf};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const REFRESH: Duration = Duration::from_secs(600);
/// Pfad zu rustdesk.exe auf diesem PC (Option, bleibt am PC), leer = Standardordner
pub const PATH_KEY: &str = "RustDeskPath";
/// Zugeklappter Abschnitt und aufgeklappte Adressbücher, lokal wie `app::FAV_COLLAPSED`
const COLLAPSED: &str = "~rustdesk-collapsed";
const BOOK_OPEN: &str = "~rustdesk-book:";

/// Zugang zum RustDesk-Server, je Konto versiegelt in `user_prefs`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    pub url: String,
    pub token: String,
    /// Kennwörter aus dem Adressbuch an RustDesk übergeben
    pub pass_password: bool,
    /// Angezeigte Adressbücher (Kennungen, auch `DEVICE_LIST`), `None` = alle, auch künftige
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only: Option<Vec<String>>,
}

impl Default for Account {
    fn default() -> Self {
        Account { url: String::new(), token: String::new(), pass_password: true, only: None }
    }
}

/// Ohne Token, damit er in keiner Ausgabe mit `{:?}` landet.
impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account").field("url", &self.url).field("token", &if self.token.is_empty() { "" } else { "***" }).field("pass_password", &self.pass_password).field("only", &self.only).finish()
    }
}

impl Account {
    /// Ist beides eingetragen?
    pub fn complete(&self) -> bool {
        !self.url.trim().is_empty() && !self.token.trim().is_empty()
    }

    fn shows(&self, guid: &str) -> bool {
        self.only.as_ref().is_none_or(|v| v.iter().any(|g| g == guid))
    }
}

/// Gerät aus einem Adressbuch. Absichtlich ohne `Debug`, es trägt ein Kennwort.
#[derive(Clone, Default)]
pub struct Device {
    pub id: String,
    pub alias: String,
    pub hostname: String,
    pub username: String,
    pub platform: String,
    pub tags: Vec<String>,
    pub note: String,
    /// Nur in der Geräteliste: Gerätegruppe, zugeordneter Benutzer, zuletzt online (Ortszeit)
    pub group: String,
    pub owner: String,
    pub last_online: String,
    password: String,
}

impl Device {
    /// Name im Baum: der Alias, sonst wie in RustDesk `benutzer@pc`, zuletzt die ID.
    pub fn label(&self) -> String {
        if !self.alias.is_empty() {
            return self.alias.clone();
        }
        let at = self.at();
        if at.is_empty() { self.id.clone() } else { at }
    }

    /// `benutzer@pc`; fehlt eins von beiden, nur das andere.
    fn at(&self) -> String {
        [self.username.as_str(), self.hostname.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("@")
    }

    /// Passt das Gerät zum Suchtext `q` (klein, ohne Rand)? IDs auch mit Leerzeichen ("123 456 789").
    fn matches(&self, q: &str, notes: bool) -> bool {
        let has = |s: &str| s.to_lowercase().contains(q);
        let digits = q.replace(' ', "");
        has(&self.alias) || has(&self.at()) || (!digits.is_empty() && self.id.to_lowercase().contains(&digits)) || self.tags.iter().any(|t| has(t)) || has(&self.group) || (notes && has(&self.note))
    }
}

/// Kennung der Geräteliste unter den Adressbüchern
pub const DEVICE_LIST: &str = "~devices";

/// Adressbuch mit seinen Geräten, ebenfalls ohne `Debug`. Die Geräteliste des Servers steht als
/// letztes dabei (`DEVICE_LIST`).
pub struct Book {
    pub guid: String,
    pub name: String,
    password: String,
    /// Leer, solange das Adressbuch abgewählt ist
    pub devices: Vec<Device>,
    /// Steht es im Baum (`Account::only`)?
    pub shown: bool,
    /// Darf das Konto Geräte aufnehmen, und sehen andere sie dann auch?
    pub writable: bool,
    pub shared: bool,
}

/// Ergebnis eines Abrufs; `note`: die Adressbücher sind da, die Geräteliste aber nicht.
pub struct Loaded {
    pub books: Vec<Book>,
    pub note: Option<String>,
}

pub type Fetched = Result<Loaded, String>;

/// Stand des Abschnitts, nur im Speicher.
#[derive(Default)]
pub struct State {
    pub books: Vec<Book>,
    pub error: Option<String>,
    /// Zugang, mit dem geladen wurde; ein anderer leert alles
    account: Option<Account>,
    rx: Option<Receiver<Fetched>>,
    next: Option<Instant>,
    pub collapsed: bool,
    open: HashSet<String>,
    /// Markiertes Gerät (Adressbuch, ID); gilt nur, solange im Baum sonst nichts ausgewählt ist
    pub selected: Option<(String, String)>,
    /// ID des Geräts aus der Geräteliste, das gerade gezogen wird
    drag: Option<String>,
    adding: Option<add::Adding>,
    /// Foto mit erfundenen Geräten: kein Abruf
    demo: bool,
}

impl State {
    pub fn loading(&self) -> bool {
        self.rx.is_some()
    }
}

/// Zugang des angemeldeten Kontos, wenn der Abschnitt gebraucht wird.
fn wanted(app: &App) -> Option<Account> {
    if !visible(app) {
        return None;
    }
    app.prefs.rustdesk.clone().filter(Account::complete)
}

/// Gibt es den Abschnitt (Ansicht > RustDesk > Anzeigen, ab Werk aus)? Ohne Zugang nur die Kopfzeile.
pub fn visible(app: &App) -> bool {
    app.db_ready() && app.cfg_bool("ShowRustDesk")
}

/// Ist der Zugang eingetragen?
pub fn configured(app: &App) -> bool {
    app.rustdesk.demo || app.prefs.rustdesk.as_ref().is_some_and(Account::complete)
}

/// Einmal je Bild: Antwort abholen, fällige Abrufe starten, nach Sperren, Abmelden oder anderem
/// Zugang alles vergessen. Ein laufender Abruf wird dabei verworfen.
pub fn poll(app: &mut App) {
    if app.rustdesk.demo {
        return;
    }
    let want = wanted(app);
    if want != app.rustdesk.account {
        let s = &mut app.rustdesk;
        match (&want, &s.account) {
            // Nur die Auswahl ist anders: Stand behalten, Abgewähltes gleich ausblenden, neu laden
            (Some(a), Some(b)) if a.url == b.url && a.token == b.token => {
                s.books.iter_mut().for_each(|b| b.shown = a.shows(&b.guid));
                if a.only != b.only {
                    s.rx = None;
                    s.next = None;
                }
                s.account = want.clone();
            }
            _ => {
                app.rustdesk = State { account: want.clone(), ..State::default() };
                load_open(app);
            }
        }
    }
    let Some(acc) = want else { return };
    add::poll(app);
    let got = match app.rustdesk.rx.as_ref().map(|rx| rx.try_recv()) {
        Some(Ok(r)) => Some(r),
        Some(Err(TryRecvError::Disconnected)) => Some(Err(t("Der Abruf ist abgebrochen.", "The request was aborted.").to_string())),
        _ => None,
    };
    if let Some(r) = got {
        app.rustdesk.rx = None;
        app.rustdesk.next = Some(Instant::now() + REFRESH);
        let error = match r {
            Ok(l) => {
                app.rustdesk.books = l.books;
                load_open(app);
                l.note
            }
            // Der letzte Stand bleibt stehen
            Err(e) => Some(e),
        };
        // Ins Logbuch nur, dass es klemmt, und das einmal: der Grund kann vom Server stammen
        if error.is_some() && app.rustdesk.error.is_none() {
            app.log("Warning", t("RustDesk: Abruf unvollständig oder gescheitert, Grund am Warnzeichen im Baum", "RustDesk: request incomplete or failed, reason at the warning sign in the tree"), "RustDesk.AddressBook");
        }
        app.rustdesk.error = error;
    }
    if app.rustdesk.rx.is_none() {
        let now = Instant::now();
        let due = app.rustdesk.next.unwrap_or(now);
        if due <= now {
            app.rustdesk.rx = Some(start(acc, &app.ctx));
        } else {
            app.ctx.request_repaint_after(due - now);
        }
    }
}

/// Abruf in einem eigenen Thread; auch für "Verbindung testen" in den Optionen.
pub fn start(acc: Account, ctx: &egui::Context) -> Receiver<Fetched> {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(api::fetch(&acc));
        ctx.request_repaint();
    });
    rx
}

pub fn refresh(app: &mut App) {
    if app.rustdesk.rx.is_none() {
        app.rustdesk.next = None;
        app.ctx.request_repaint();
    }
}

/// Aufgeklapptes aus der lokalen Ablage (wie Ordner und Favoriten). Was in dieser Sitzung
/// aufgeklappt wurde, bleibt es auch ohne "Ordnerzustand speichern".
fn load_open(app: &mut App) {
    if !app.cfg_bool("RestoreFolderState") {
        return;
    }
    app.rustdesk.collapsed = app.db.local_flag(COLLAPSED);
    let open = app.rustdesk.books.iter().map(|b| b.guid.clone()).filter(|g| app.db.local_flag(&format!("{BOOK_OPEN}{g}"))).collect();
    app.rustdesk.open = open;
}

/// Klappt den Abschnitt (`None`) oder ein Adressbuch um; gemerkt nur mit "Ordnerzustand speichern".
fn toggle(app: &mut App, book: Option<&str>) {
    let (key, on) = match book {
        None => {
            app.rustdesk.collapsed = !app.rustdesk.collapsed;
            (COLLAPSED.to_string(), app.rustdesk.collapsed)
        }
        Some(g) => {
            let on = !app.rustdesk.open.remove(g);
            if on {
                app.rustdesk.open.insert(g.to_string());
            }
            (format!("{BOOK_OPEN}{g}"), on)
        }
    };
    if app.cfg_bool("RestoreFolderState") && !app.rustdesk.demo {
        app.db.set_folder_expanded(&key, on);
    }
}

// ---- Verbinden --------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Control,
    Files,
    Terminal,
}

impl Kind {
    /// Name in der Befehlszeile (`--connect`) und in der Adresse (`rustdesk://connect/...`)
    fn verb(self) -> &'static str {
        match self {
            Kind::Control => "connect",
            Kind::Files => "file-transfer",
            Kind::Terminal => "terminal",
        }
    }
}

/// Darf die ID in die Befehlszeile? Sie kommt vom Server und darf weder ein Schalter sein noch
/// etwas anhängen.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 100 && !id.starts_with('-') && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@:".contains(c))
}

fn harmless(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-_.".contains(&b)
}

/// Aufruf von RustDesk. Ein Kennwort mit Sonderzeichen geht als kodierte Adresse mit: RustDesk
/// setzt `--password` sonst ungeschützt in eine solche Adresse ein und verliert etwa alles ab `&`.
/// Beide Formen enthalten nie Leerzeichen im Wert oder Anführungszeichen.
fn arguments(kind: Kind, id: &str, password: &str, exe: &Path) -> Option<String> {
    if !valid_id(id) {
        return None;
    }
    let verb = kind.verb();
    if password.is_empty() {
        return Some(format!("--{verb} {id}"));
    }
    if !password.starts_with('-') && password.bytes().all(harmless) {
        return Some(format!("--{verb} {id} --password {password}"));
    }
    let enc: String = password.bytes().map(|b| if harmless(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    // Umbenannte Clients (Custom Client) hören auf ihren eigenen Namen
    let scheme = exe.file_stem().and_then(|s| s.to_str()).map(str::to_ascii_lowercase).filter(|s| s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-+.".contains(&b))).unwrap_or_else(|| "rustdesk".into());
    Some(format!("{scheme}://{verb}/{id}?password={enc}"))
}

/// Kennwort fürs Verbinden: erst das am Gerät, sonst das des Adressbuchs.
fn password_for<'a>(b: &'a Book, d: &'a Device) -> &'a str {
    if d.password.is_empty() {
        &b.password
    } else {
        &d.password
    }
}

/// Ordner, in den RustDesk sich installiert.
pub fn default_exe() -> PathBuf {
    Path::new(&std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into())).join("RustDesk").join("rustdesk.exe")
}

fn exe_path(app: &App) -> PathBuf {
    let own = app.cfg_str(PATH_KEY);
    match own.trim().trim_matches('"') {
        "" => default_exe(),
        p => p.into(),
    }
}

/// Startet die Sitzung im installierten RustDesk-Client.
pub fn connect(app: &mut App, book: &str, id: &str, kind: Kind) {
    let pass = app.prefs.rustdesk.as_ref().is_some_and(|a| a.pass_password);
    let exe = exe_path(app);
    let found = app.rustdesk.books.iter().find(|b| b.guid == book).and_then(|b| b.devices.iter().find(|d| d.id == id).map(|d| (b, d)));
    let Some((name, args)) = found.map(|(b, d)| (d.label(), arguments(kind, id, if pass { password_for(b, d) } else { "" }, &exe))) else { return };
    let Some(args) = args else {
        return app.error("RustDesk", &tf("Die ID von {} enthält Zeichen, die nicht erlaubt sind.", "The ID of {} contains characters that are not allowed.", &[&name]));
    };
    if !exe.is_file() {
        return app.error(
            "RustDesk",
            &tf(
                "RustDesk wurde nicht gefunden: {}\nIst es woanders installiert, gehört der Pfad unter Optionen > Einstellungen > Programme > RustDesk.",
                "RustDesk was not found: {}\nIf it is installed elsewhere, set the path under Options > Settings > Programs > RustDesk.",
                &[&exe.display().to_string()],
            ),
        );
    }
    match crate::winutil::shell_execute(&exe.display().to_string(), &args, "", false, true) {
        Ok(_) => app.log("Info", &format!("RustDesk ({}) -> {name} ({id})", kind.verb()), "RustDesk.Connect"),
        Err(e) => app.error("RustDesk", &e),
    }
}

/// Foto (`REMOTEJECT_DIALOG=rustdesk`): erfundene Adressbücher, kein Abruf.
pub fn demo(app: &mut App) {
    let dev = |id: &str, alias: &str, host: &str, user: &str, tags: &[&str]| Device {
        id: id.into(),
        alias: alias.into(),
        hostname: host.into(),
        username: user.into(),
        platform: "Windows".into(),
        tags: tags.iter().map(|s| s.to_string()).collect(),
        ..Device::default()
    };
    let book = |guid: &str, name: &str, devices| Book { guid: guid.into(), name: name.into(), password: String::new(), devices, shown: true, writable: guid != "w" && guid != DEVICE_LIST, shared: guid != "p" };
    app.set_cfg_bool("ShowRustDesk", true);
    app.rustdesk = State {
        books: vec![
            book("p", t("Mein Adressbuch", "My address book"), vec![dev("100200300", "", "NB-TEST-01", "test", &[])]),
            book("s", "Clients", vec![dev("111222333", "Buchhaltung 1", "PC-BH-01", "test1", &["Verwaltung"]), dev("111222334", "Empfang", "PC-EMP-01", "test2", &["Verwaltung"]), dev("111222335", "Lager Scanner", "PC-LAG-02", "lager", &["Lager"])]),
            book("w", "Werkstatt", vec![dev("444555666", "", "PC-WS-01", "", &[])]),
            book(DEVICE_LIST, t("Geräteliste", "Device list"), vec![dev("777888999", "", "NB-NEU-07", "", &[])]),
        ],
        open: ["s".to_string()].into(),
        selected: Some(("s".into(), "111222334".into())),
        demo: true,
        ..State::default()
    };
    app.selected = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_safe() {
        let exe = Path::new("C:\\Program Files\\RustDesk\\rustdesk.exe");
        let a = |k, id: &str, pw: &str| arguments(k, id, pw, exe);
        assert_eq!(a(Kind::Control, "123456789", "").as_deref(), Some("--connect 123456789"));
        assert_eq!(a(Kind::Files, "pc-1@srv.test:21116", "").as_deref(), Some("--file-transfer pc-1@srv.test:21116"));
        assert_eq!(a(Kind::Terminal, "1", "abc.1").as_deref(), Some("--terminal 1 --password abc.1"));
        assert_eq!(a(Kind::Control, "1", "a&b #%+\"ü").as_deref(), Some("rustdesk://connect/1?password=a%26b%20%23%25%2B%22%C3%BC"));
        assert_eq!(a(Kind::Control, "1", "--elevate").as_deref(), Some("rustdesk://connect/1?password=--elevate"), "nie als Schalter");
        assert_eq!(arguments(Kind::Control, "1", "a b", Path::new("D:\\x\\Firma.exe")).as_deref(), Some("firma://connect/1?password=a%20b"));
        assert_eq!(arguments(Kind::Files, "1", "a&b", Path::new("C:\\Program Files\\Firma-Desk\\Firma-Desk.exe")).as_deref(), Some("firma-desk://file-transfer/1?password=a%26b"));
        for bad in ["", "-x", "--password", "1 --password x", "1\"", "1?password=x", "1/r", "ä", "1\n2"] {
            assert_eq!(a(Kind::Control, bad, ""), None, "{bad:?}");
        }
    }

    fn poll_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let until = Instant::now() + Duration::from_secs(20);
        while !done(app) {
            assert!(Instant::now() < until, "Abruf kommt nicht: {:?}", app.rustdesk.error);
            poll(app);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Eintragen lädt, Sperren und Ausblenden vergessen alles, ein Fehler lässt den letzten Stand
    /// stehen, ein anderer Zugang nicht. Nichts davon landet auf der Platte oder im Logbuch.
    #[test]
    fn loads_keeps_and_forgets() {
        use api::tests::{account, fake, json};
        let (_g, mut app) = crate::testutil::demo_app("rustdesk", None);
        let ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let o = ok.clone();
        let url = fake(move |p, _| {
            if !o.load(std::sync::atomic::Ordering::SeqCst) {
                return (500, String::new(), String::new());
            }
            json(match p {
                _ if p.contains("/api/devices") => r#"{"data":[]}"#,
                _ if p.contains("personal") => r#"{"guid":"p"}"#,
                _ if p.contains("profiles") => r#"{"data":[{"guid":"s","name":"S"}]}"#,
                _ => r#"{"data":[{"id":"4711","alias":"GERAETXY","password":"PWXY"}]}"#,
            })
        });
        poll(&mut app);
        assert!(!visible(&app) && tree::lines(&app).is_empty(), "ab Werk aus");
        app.set_rustdesk(account(&url)).unwrap();
        poll(&mut app);
        assert!(!app.rustdesk.loading(), "ausgeblendet kein Abruf");
        app.set_rustdesk(Account::default()).unwrap();
        app.set_cfg_bool("ShowRustDesk", true);
        poll(&mut app);
        assert!(!app.rustdesk.loading() && !configured(&app), "ohne Zugang kein Abruf");
        assert_eq!(tree::lines(&app), [tree::Line::Head], "nur der Hinweis zum Einrichten");
        app.set_rustdesk(account(&url)).unwrap();
        poll_until(&mut app, |a| !a.rustdesk.books.is_empty());
        assert_eq!(app.rustdesk.books.len(), 3);
        // Auswahl: Abgewähltes verschwindet sofort, der Stand bleibt, danach wird neu geladen
        let mut a = app.prefs.rustdesk.clone().unwrap();
        a.only = Some(vec!["s".into()]);
        app.set_rustdesk(a.clone()).unwrap();
        poll(&mut app);
        let shown = |app: &App| app.rustdesk.books.iter().filter(|b| b.shown).map(|b| b.guid.clone()).collect::<Vec<_>>();
        assert_eq!(shown(&app), ["s"]);
        assert!(app.rustdesk.loading());
        poll_until(&mut app, |a| !a.rustdesk.loading());
        assert!(app.rustdesk.books.iter().all(|b| b.shown || b.devices.is_empty()));
        a.only = None;
        app.set_rustdesk(a).unwrap();
        poll(&mut app);
        poll_until(&mut app, |a| !a.rustdesk.loading());
        assert_eq!(shown(&app).len(), 3);
        // Fehler: Stand bleibt, Grund steht da
        ok.store(false, std::sync::atomic::Ordering::SeqCst);
        refresh(&mut app);
        poll_until(&mut app, |a| a.rustdesk.error.is_some());
        assert_eq!(app.rustdesk.books.len(), 3);
        ok.store(true, std::sync::atomic::Ordering::SeqCst);
        refresh(&mut app);
        poll_until(&mut app, |a| a.rustdesk.error.is_none() && !a.rustdesk.loading());
        // Aufgeklapptes übersteht den nächsten Abruf
        toggle(&mut app, Some("s"));
        refresh(&mut app);
        poll(&mut app);
        poll_until(&mut app, |a| !a.rustdesk.loading());
        assert!(app.rustdesk.open.contains("s"));
        let dir = crate::winutil::data_dir();
        for e in walk(&dir) {
            let b = std::fs::read(&e).unwrap_or_default();
            for s in ["GERAETXY", "PWXY", "tok-123"] {
                assert!(!b.windows(s.len()).any(|w| w == s.as_bytes()), "{s} in {}", e.display());
            }
        }
        app.set_cfg_bool("ShowRustDesk", false);
        poll(&mut app);
        assert!(app.rustdesk.books.is_empty() && !visible(&app));
        app.set_cfg_bool("ShowRustDesk", true);
        poll_until(&mut app, |a| !a.rustdesk.books.is_empty());
        app.lock();
        poll(&mut app);
        assert!(app.rustdesk.books.is_empty() && !app.rustdesk.loading(), "gesperrt");
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut v = Vec::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                v.extend(walk(&e.path()));
            } else {
                v.push(e.path());
            }
        }
        v
    }

    /// Ohne installiertes RustDesk: Meldung mit Pfad, nichts gestartet; ein Gerät, das es nicht
    /// mehr gibt, tut nichts.
    #[test]
    fn missing_client_is_explained() {
        let (_g, mut app) = crate::testutil::demo_app("rustdesk-exe", None);
        demo(&mut app);
        app.set_cfg(PATH_KEY, "C:\\gibt\\es\\nicht\\rustdesk.exe");
        app.new_dialogs.clear();
        connect(&mut app, "s", "weg", Kind::Control);
        assert!(app.new_dialogs.is_empty());
        connect(&mut app, "s", "111222334", Kind::Control);
        assert_eq!(app.new_dialogs.len(), 1);
    }

    /// Aufnehmen: danach steht das Gerät nach frischem Abruf im Adressbuch; ein zweites Mal geht
    /// nichts an den Server.
    #[test]
    fn adds_and_reloads() {
        use api::tests::{account, fake_rw, json, plain};
        let (_g, mut app) = crate::testutil::demo_app("rustdesk-add", None);
        let n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = n.clone();
        let url = fake_rw(move |m, p, _| {
            use std::sync::atomic::Ordering::SeqCst;
            if m == "POST" {
                c.fetch_add(1, SeqCst);
                return plain(200);
            }
            json(match p {
                _ if p.contains("personal") => r#"{"guid":"p"}"#,
                _ if p.contains("profiles") => r#"{"data":[{"guid":"s","name":"S","rule":2}]}"#,
                _ if p.contains("/api/devices") => r#"{"data":[{"id":"4711","info":{"device_name":"PC-1","username":"max"}}]}"#,
                _ if p.contains("ab=s") && c.load(SeqCst) > 0 => r#"{"data":[{"id":"4711","hostname":"PC-1","username":"max"}]}"#,
                _ => r#"{"data":[]}"#,
            })
        });
        app.set_rustdesk(account(&url)).unwrap();
        app.set_cfg_bool("ShowRustDesk", true);
        poll_until(&mut app, |a| !a.rustdesk.books.is_empty());
        let count = |app: &App| app.rustdesk.books.iter().find(|b| b.guid == "s").unwrap().devices.len();
        assert_eq!(count(&app), 0);
        app.new_dialogs.clear();
        add::propose(&mut app, "4711", "s");
        assert_eq!((app.new_dialogs.len(), n.load(std::sync::atomic::Ordering::SeqCst)), (1, 0), "erst die Rückfrage");
        app.new_dialogs.clear();
        add::add_now(&mut app, "4711", "s");
        poll_until(&mut app, |a| a.rustdesk.adding.is_none() && !a.rustdesk.loading() && count(a) == 1);
        assert!(app.new_dialogs.is_empty() && app.status.contains("max@PC-1"), "{}", app.status);
        add::propose(&mut app, "4711", "s");
        assert_eq!(app.new_dialogs.len(), 1, "Hinweis: steht schon drin");
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Gesperrt: nichts geht mehr hinaus
        app.lock();
        poll(&mut app);
        add::add_now(&mut app, "4711", "p");
        assert!(app.rustdesk.adding.is_none());
    }

    #[test]
    fn token_stays_out_of_debug() {
        let a = Account { url: "https://x".into(), token: "geheim".into(), ..Default::default() };
        assert!(!format!("{a:?}").contains("geheim"));
        // Auch nicht über das gelesene JSON, das `Prefs` aufhebt
        let p: crate::dbfile::prefs::Prefs = serde_json::from_str(r#"{"rustdesk":{"url":"x","token":"geheim"}}"#).unwrap();
        assert_eq!(p.rustdesk.as_ref().unwrap().token, "geheim");
        assert!(!format!("{p:?}").contains("geheim"));
    }

    #[test]
    fn search_and_password_choice() {
        let d = Device { id: "123456789".into(), alias: "Empfang".into(), hostname: "PC-7".into(), username: "max.muster".into(), tags: vec!["Büro".into()], note: "Drucker".into(), ..Default::default() };
        for q in ["empf", "pc-7", "max.mu", "muster@pc", "123 456", "büro"] {
            assert!(d.matches(q, false), "{q}");
        }
        let named = |alias: &str, user: &str, host: &str| Device { id: "1".into(), alias: alias.into(), username: user.into(), hostname: host.into(), ..Default::default() }.label();
        assert_eq!([named("A", "u", "h"), named("", "u", "h"), named("", "", "h"), named("", "u", ""), named("", "", "")], ["A", "u@h", "h", "u", "1"]);
        assert!(!d.matches("drucker", false) && d.matches("drucker", true) && !d.matches("lager", true));
        let b = Book { guid: "g".into(), name: "n".into(), password: "buch".into(), devices: vec![], shown: true, writable: true, shared: true };
        assert_eq!(password_for(&b, &d), "buch");
        assert_eq!(password_for(&b, &Device { password: "eigen".into(), ..d }), "eigen");
    }
}
