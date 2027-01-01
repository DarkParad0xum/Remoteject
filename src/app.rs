//! Programmzustand und Logik. Oberfläche des Hauptfensters steht in `mainui.rs`,
//! Dialoge in `dialogs/`, Ansichten im Dokumentbereich in `tabs/`.

use crate::icons::Glyph;
use crate::fault::{Fault, Kind};
use crate::i18n::{sample, t, tf};
use crate::model::*;
use crate::session::{LaunchSpec, SessEvent, SessState, Sessions};
use crate::theme::{Choice, Palette, ThemeMode};
use std::collections::HashMap;
use std::time::Instant;

/// Ein Knoten im Verbindungsbaum.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Node {
    Folder(String),
    Conn(String),
}

/// Ansicht im Dokumentbereich (Externe Anwendungen, Logbuch, ...).
pub trait TabView {
    fn title(&self) -> String;
    fn glyph(&self) -> Glyph;
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App);
    /// Eindeutiger Schlüssel, damit dieselbe Ansicht nicht doppelt geöffnet wird.
    fn key(&self) -> String {
        self.title()
    }
    /// Eigener Dialog der Ansicht offen: globale Tastenkürzel (Strg+F, Tasten des Baums) wirken
    /// dann nicht, sie gehören den Eingaben darin.
    fn captures_keys(&self) -> bool {
        false
    }
    /// Die App wird gesperrt: offene Formulare mit Geheimnissen schließen und nullen.
    fn on_lock(&mut self) {}
}

pub enum Tab {
    Session { id: u64 },
    View(Box<dyn TabView>),
}

/// Ein Dialogfenster. `show` gibt `false` zurück, wenn es geschlossen werden soll.
pub trait DialogView {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool;
    /// Eingebettete Sitzungsfenster verstecken, solange der Dialog offen ist.
    fn blocks_sessions(&self) -> bool {
        true
    }
    /// Hauptfenster dahinter sperren. Nicht bei Anmeldungen, für die man daneben etwa den OTP-Code
    /// aus dem Infobereich kopiert, und nicht beim Ausschnitt.
    fn modal(&self) -> bool {
        !self.is_snip()
    }
    /// Ausschnitt über einer Sitzung (`snip::SnipView`): ein neuer Screenshot macht ihn zu
    fn is_snip(&self) -> bool {
        false
    }
    /// Rückfrage vor dem Beenden (`main::handle_close`): ein zweiter Klick auf X öffnet keine weitere
    fn asks_quit(&self) -> bool {
        false
    }
    /// Erzwungenes "Anmeldung absichern" (`SecurityDlg { forced: true }`): davon gibt es nur einen
    fn enforces_factors(&self) -> bool {
        false
    }
    /// Genau diese Meldung (`MsgBox` ohne Rückfrage)? Eine zweite gleiche käme nur obendrauf
    fn is_message(&self, _title: &str, _text: &str) -> bool {
        false
    }
    /// Für Tests: der Dialog als `Any`, damit sich prüfen lässt, welcher offen ist
    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }
}

pub type Callback = Box<dyn FnOnce(&mut App)>;

/// Einfache Meldung / Rückfrage.
/// Was ein Löschen im Baum weggenommen hat.
#[derive(Clone)]
pub struct DeleteStep {
    /// Kennung ab dem Klick: "Rückgängig" gehört zu genau diesem Löschen
    id: u64,
    /// Noch nicht gelöscht (der Vorgang wartet oder scheitert noch)
    pending: bool,
    /// Wird gerade zurückgeholt
    undoing: bool,
    /// "Ordner 'Kunden' mit 34 Verbindungen" (`App::describe`)
    pub what: String,
    /// Der gelöschte Eintrag selbst
    node: Node,
    /// Ordner, dann Verbindungen, die genau dieser Schritt gelöscht hat
    nodes: Vec<Node>,
    /// Statuszeile dazu: solange sie steht, bietet die Statusleiste "Rückgängig" an
    pub status: String,
}

pub struct MsgBox {
    pub title: String,
    pub text: String,
    pub glyph: Glyph,
    pub yes_no: bool,
    pub on_yes: Option<Callback>,
}

impl DialogView for MsgBox {
    fn is_message(&self, title: &str, text: &str) -> bool {
        !self.yes_no && self.title == title && self.text == text
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut keep = true;
        let mut open = true;
        let dark = app.pal.dark;
        crate::ui_util::titled(ctx, egui::Window::new(self.title.as_str())
            .id(egui::Id::new(("msgbox", self.title.as_str(), self.text.as_str())))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .min_width(340.0)
            , self.glyph, self.title.as_str(), Some(&mut open), |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(32.0, 32.0), egui::Sense::hover());
                    crate::icons::paint(ui.painter(), r, self.glyph, dark);
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(self.title.as_str()).size(15.0).color(app.pal.label_blue));
                        ui.add_space(4.0);
                        ui.label(self.text.as_str());
                    });
                });
                ui.add_space(10.0);
                ui.separator();
                crate::ui_util::footer_row(ui, |ui| {
                    if self.yes_no {
                        let (yes, no) = crate::ui_util::main_and_cancel(ui, t("Ja", "Yes"), true, t("Nein", "No"));
                        if no.clicked() {
                            keep = false;
                        }
                        if yes.clicked() {
                            if let Some(cb) = self.on_yes.take() {
                                app.after.push(cb);
                            }
                            keep = false;
                        }
                    } else if crate::ui_util::icon_button(ui, Glyph::Save, "OK", true).clicked() {
                        if let Some(cb) = self.on_yes.take() {
                            app.after.push(cb);
                        }
                        keep = false;
                    }
                });
            });
        keep && open
    }
}

/// Was mit dem Bild der Sitzung geschieht (Toolbar "Screenshot" und der Pfeil daneben).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ShotKind {
    Save,
    Copy,
    Snip,
}

/// Aufnahme, die auf das Schließen des Menüs wartet.
pub struct ShotDue {
    id: u64,
    kind: ShotKind,
    asked: Instant,
    /// Seit wann nichts mehr über der Sitzung liegt
    clear: Option<Instant>,
}

#[derive(Default)]
pub struct ScreenshotJob {
    pub path: std::path::PathBuf,
    pub requested: bool,
    pub image: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<egui::ColorImage>>>>,
}

pub struct App {
    pub db: Box<dyn crate::store::Store>,
    pub pal: Palette,
    /// Gewählte Themes, hell und dunkel; `pal` ist die Palette dazu
    pub look: Choice,
    /// Oberfläche in Prozent (Ansicht > Schriftgröße), wie sie gerade gilt
    pub text_size: u32,
    pub cfg: HashMap<String, String>,
    pub folders: Vec<Folder>,
    pub conns: Vec<Connection>,
    pub creds: Vec<Credential>,
    pub profiles: Vec<SettingProfile>,
    pub apps: Vec<ExtApp>,
    pub keyseqs: Vec<KeySequence>,
    pub icons: Vec<IconRow>,
    pub icon_tex: HashMap<String, egui::TextureHandle>,
    pub selected: Option<Node>,
    pub search: String,
    pub quick: String,
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    /// Erster Tab, den die Tableiste zeichnet: rückt nach rechts, damit der aktive zu sehen ist
    pub tab_first: usize,
    pub dialogs: Vec<Box<dyn DialogView>>,
    pub new_dialogs: Vec<Box<dyn DialogView>>,
    /// Karten im Infobereich unter dem Baum (`infopanel`), etwa der aktuelle OTP-Code
    pub info_cards: Vec<crate::infopanel::InfoCard>,
    /// Wie oft der Schlüssel im Reiter die Anmeldedaten erneut geschickt hat (Tests)
    pub relogin_count: u32,
    pub after: Vec<Callback>,
    pub status: String,
    pub sessions: Sessions,
    pub host_hwnd: Option<crate::winutil::Hwnd>,
    pub tab_rect: Option<egui::Rect>,
    pub title_bar: frameject::titlebar::TitleBar,
    pub about: frameject::about::About,
    pub frame_no: u64,
    /// Schrift des Programms, die gerade geladen ist (`mainui::sync_ui_font`)
    pub ui_font: String,
    pub screenshot: Option<ScreenshotJob>,
    pub locked: bool,
    pub lock_input: String,
    /// Meldung nach gescheitertem Entsperren
    pub lock_error: Option<String>,
    /// Schlüsseldatei am Sperrbildschirm (nur bei Konten mit Schlüsseldatei), vorbelegt aus der Liste
    pub lock_keyfile: String,
    pub tab_swap: bool,
    pub last_swap: Instant,
    /// Reconnect-Timer: alle ReconnectTime Sekunden
    pub last_reconnect_tick: Instant,
    pub started: Instant,
    pub popup_open: bool,
    /// Das Hauptfenster hält die Maus, weil ein Menü über einer Sitzung im Tab offen ist
    /// (`menu_over_session`)
    mouse_held: bool,
    pub tree_drag: Option<Node>,
    /// Abschnitte im Baum: was gerade dasteht und welcher gezogen wird
    pub sections: crate::sections::State,
    pub rename: Option<(Node, String)>,
    /// Bildschirmfoto (`REMOTEJECT_DIALOG=connmenu`): Kontextmenü dieses Eintrags im Baum offen halten
    pub shot_menu: Option<Node>,
    /// Bildschirmfoto (`REMOTEJECT_DIALOG=designmenu`): Ansicht > Design offen halten
    pub shot_design: bool,
    /// Bildschirmfoto (`REMOTEJECT_DIALOG=optionsmenu`): Menü Optionen offen halten
    pub shot_options: bool,
    shot_due: Option<ShotDue>,
    /// Geschützte Ordner unter den sichtbaren (IDs klein), für das Schloss im Baum; neu mit `reload_all`
    pub protected: std::collections::HashSet<String>,
    /// Eigener, offener persönlicher Bereich (ID wie gespeichert); neu mit `reload_all`
    pub personal: Option<String>,
    /// Richtlinie der Datenbank; neu mit `reload_all`
    pub policy: crate::dialogs::dbsettings::Policy,
    /// Eigene Favoriten (Verbindungs-IDs klein, auch nicht sichtbare). `own_prefs` prüft
    /// Schlüssel und öffnet eine Box, deshalb nie je Bild: neu mit `reload_all` und `set_favorite`
    pub favorites: std::collections::HashSet<String>,
    /// Eigene persönliche Einstellungen (Zeile `user_prefs`), von `reload_prefs` gelesen.
    pub prefs: crate::dbfile::prefs::Prefs,
    /// Geänderte wandernde Einstellungen (`AccountPart`), noch nicht im Konto; `flush_account`
    /// schreibt sie in einem Zug. Die Überlagerung aus dem Konto lässt sie aus.
    pub account_pending: std::collections::BTreeMap<String, String>,
    /// Wann `poll_account_flush` den Puffer schreibt (`ACCOUNT_DELAY` nach der letzten Änderung)
    pub account_due: Option<Instant>,
    /// Beim nächsten `reload_all` (entsperrt) vorgemerkte Werte nachschreiben und den Umstieg
    /// versuchen: gesetzt beim Öffnen einer Datenbank (`replace_db`)
    account_sync_due: bool,
    /// Hinweis aus `account_warn` für `show_account_hint`, bis zum nächsten `flush_account`
    account_hint: Option<String>,
    /// Die Auswahl im Baum stammt aus dem Favoritenabschnitt (dort hervorgehoben, nicht im Ordner)
    pub selected_fav: bool,
    /// Adressbücher des RustDesk-Servers im Baum, nur im Speicher
    pub rustdesk: crate::rustdesk::State,
    /// Computer aus dem AD im Baum, nur im Speicher
    pub remotehelp: crate::remotehelp::State,
    /// OUs der Remotehilfe aus den Datenbank-Einstellungen, leer = nicht eingerichtet (`reload_policy`)
    pub remotehelp_ou: String,
    /// Sekunden, nach denen die Remotehilfe einen Computer neu fragt (Datenbank-Einstellungen)
    pub remotehelp_secs: u32,
    /// Favoritenabschnitt zugeklappt (lokal, `FAV_COLLAPSED`); neu mit `reload_all`
    pub fav_collapsed: bool,
    /// Superadmin-Eintrag für das Menü Sicherheit (die Gültigkeit kostet eine Signaturprüfung, deshalb
    /// nicht je Bild); neu mit `refresh_superadmin`, auch aus `reload_all`
    pub superadmin: Option<crate::dbfile::superadmin::SuperadminInfo>,
    /// Notfallschlüssel eingerichtet (ohne ihn kein Superadmin); neu wie `superadmin`
    pub escrow_set: bool,
    /// Einträge der Sprungliste beim letzten Aufbau (`jumplist::update`); `None` vor dem ersten.
    /// Ändern sie sich mit `reload_all` (etwa nach einem Entzug), wird sie neu aufgebaut.
    pub jump_shown: Option<Vec<(String, String)>>,
    pub ctx: egui::Context,
    pub quit_confirmed: bool,
    /// Letztes Schreiben von `databases.json` gescheitert und schon gemeldet
    reg_failed: bool,
    /// Gemeinsamer Vorgang (`grouped`) läuft; der erste Speicherfehler darin steht in `group_err`
    in_group: bool,
    group_err: Option<Fault>,
    /// Speichern im Hintergrund (Datenbank am Server)
    pub saves: crate::saving::Saves,
    /// Arbeiten im Hintergrund (`in_background`): liefert `true`, sobald das Ergebnis verarbeitet ist
    jobs: Vec<Box<dyn FnMut(&mut App) -> bool>>,
    /// Was der Benutzer für diesen Programmlauf zugelassen hat (Befehle und Protokolldateien von PuTTY)
    allowed_cmds: std::collections::HashSet<crate::session::Consent>,
    /// Verbindungen, die noch auf ein Programm "Starte vorher" warten
    launching: Vec<String>,
    /// Neu verbinden (`reconnect`): sobald die bisherige Sitzung zu Ende ist; mit Beginn des Wartens
    restart: Vec<(String, Instant)>,
    /// "Starte nachher" je Sitzung, falls beim Ende eine andere Datenbank offen ist
    after_apps: HashMap<u64, Vec<ExtApp>>,
    /// Wiederherstellungscode, den das Konto noch nicht bestätigt hat (`dialogs::personal`)
    pub pending_code: Option<crate::dialogs::personal::PendingCode>,
    pub wts_server: String,
    pub reconnect_ids: Vec<String>,
    pub ping_results: HashMap<String, Option<u32>>,
    pub ping_rx: Option<std::sync::mpsc::Receiver<(String, Option<u32>)>>,
    pub last_idle_check: Instant,
    /// Datei-Datenbank zuletzt auf Änderungen anderer PCs geprüft
    last_file_check: Instant,
    pub tree_width: f32,
    /// Bearbeiten > Einträge wiederherstellen: Baum zeigt auch gelöschte Einträge.
    pub restore_mode: bool,
    /// Kopierte Verbindung für "Einfügen" (Menü Bearbeiten, Ordnermenü, Strg+V).
    pub clipboard_conn: Option<String>,
    /// Zählt jeden Eintrag ins Logbuch, der offene Tab lädt danach neu
    pub log_rev: u64,
    /// Gelöschtes dieser Sitzung für "Löschen rückgängig", jüngster Schritt zuletzt
    pub undo_delete: Vec<DeleteStep>,
    undo_ids: u64,
    /// Der Verbindungsbaum hat den Fokus: der letzte Klick (außerhalb der Menüleiste) lag im Baum.
    /// Nur dann wirken Strg+C, Strg+V, Strg+D, F2, Entf und die übrigen Tasten des Baums.
    pub tree_focus: bool,
    /// Ordner-Häkchen (Wurzelmenü "Checkboxen").
    pub tree_checkboxes: bool,
    pub checked: std::collections::HashSet<String>,
    pub last_size_save: Instant,
    pub tree_peek: bool,
    /// Die Auswahl kam von der Tastatur: ihre Zeile im nächsten Bild ins Sichtbare rücken
    pub tree_scroll: bool,
    /// Bekannte Datenbanken und welche aktiv ist (`databases.json`)
    pub db_reg: crate::dbreg::Registry,
    /// Nach dem Umschalten gesperrt: beim Entsperren nur laden, keine Startaktionen
    pub switched: bool,
    /// Anmeldung an einer Datenbank läuft (Anmeldebildschirm statt Sperrbildschirm)
    pub login: Option<LoginState>,
    /// Angemeldete Datenbanken, die gerade nicht aktiv sind (Index in `db_reg`), dazu der
    /// Stand von `lock_epoch` beim Parken und der Kontoschlüssel der Datenbank, wie `kek`.
    /// Geparkt wird nur entsperrt: gesperrt geht kein Weg in eine andere Datenbank.
    pub parked: HashMap<usize, (Box<dyn crate::store::Store>, u64, Option<crate::dbfile::crypto::SecretKey>)>,
    /// Zählt jedes Sperren (von Hand, nach Leerlauf, Sprungliste). Ändert er sich, während eine
    /// Datenbank geparkt ist, geht es nur über den Sperrbildschirm zu ihr zurück.
    pub lock_epoch: u64,
    /// Zählt jeden Wechsel der Datenbank: Dialoge und Rückrufe davor gehören zur alten
    pub db_switches: u64,
    /// Ergebnis der Anmeldung aus dem Hintergrund (Argon2 dauert spürbar, ein Server antwortet
    /// vielleicht nicht)
    pub login_pending: Option<std::sync::mpsc::Receiver<Opening>>,
    /// In dieser Sitzung bestätigte Fingerabdrücke von Servern (Schlüssel `ServerTarget::host_id`),
    /// noch ohne gelungene Anmeldung. Erst mit ihr kommen sie nach `db_reg.known_hosts`.
    pub confirmed_hosts: std::collections::BTreeMap<String, String>,
    /// OTP-Tickets der Server aus dieser Sitzung, Schlüssel `ticket_key` (Adresse und Konto).
    /// Gemerkt stehen sie zusätzlich in `remember.json`, sonst nirgends auf der Platte.
    session_tickets: std::collections::HashMap<String, String>,
    /// Kontoschlüssel (KEK) des angemeldeten Kontos der aktiven Datenbank: Wiederherstellen
    /// prüft damit, dass sich die Sicherung mit der aktuellen Anmeldung öffnen lässt. Nur im
    /// Speicher (beim Verwerfen genullt), nie geloggt oder gespeichert; `None` ohne Datenbank.
    pub kek: Option<crate::dbfile::crypto::SecretKey>,
    /// `db` ist nur ein leerer Platzhalter: Start mit einer Datenbankdatei, Anmeldung steht aus, oder
    /// keine Datenbank geöffnet (`no_db`)
    pub placeholder: bool,
    /// Startaktionen (`after_unlock`) sind gelaufen; sie gehören zur ersten echten Datenbank
    pub start_done: bool,
    /// Updates: laufende Prüfung, Angebot, Hooks für msiexec und Neustart (`dialogs::update`)
    pub update: crate::dialogs::update::UpdateState,
    /// Bildschirmfoto-Modus: Dateien der Demo-Datenbank. Letztes Feld, damit `db` vorher zugeht.
    pub demo: Option<DemoFiles>,
}

/// So lange wartet "Reconnect" auf das Ende der bisherigen Sitzung.
const RESTART_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Wie oft eine Datei-Datenbank nach Änderungen anderer PCs gefragt wird.
const FILE_CHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// Eingaben auf dem Anmeldebildschirm einer Datenbank.
#[derive(Default)]
pub struct LoginState {
    /// Eintrag in `db_reg`
    pub index: usize,
    pub user: String,
    /// Pfad der Schlüsseldatei, leer = keine
    pub keyfile: String,
    pub password: String,
    pub error: Option<String>,
    /// "Auf diesem PC merken"
    pub remember: bool,
    /// Öffnet gerade mit dem gemerkten Schlüssel (Server-Datenbank, im Hintergrund)
    pub auto: bool,
    /// OTP-Code, gezeigt erst, wenn die Anmeldung danach fragt (`need_otp`)
    pub otp: String,
    pub need_otp: bool,
    /// Fokus beim nächsten Bild ins OTP-Feld
    pub focus_otp: bool,
    /// Gemerkter Kontoschlüssel einer Server-Datenbank, wenn nur der OTP-Code fehlt: dann zählt
    /// nur das OTP-Feld, das Kennwort ist nicht nötig. `None` sonst.
    pub kek: Option<crate::dbfile::crypto::SecretKey>,
}

/// Was der Hintergrund-Thread der Anmeldung liefert: bei einer Datei die angemeldete Datei samt
/// Kontoschlüssel, bei einer Datenbank auf dem Server das Ergebnis von `RemoteStore::open`.
pub enum Opening {
    File(Result<(crate::dbfile::file::DbFile, crate::dbfile::crypto::SecretKey), Fault>),
    Server(crate::server::remote::Opened),
}

/// Anmeldung, wie sie im Hintergrund-Thread (oder in Tests direkt) läuft.
type LoginJob = Box<dyn FnOnce() -> Opening + Send>;

/// Angaben für eine neue Datenbank.
pub struct NewDb {
    pub name: String,
    pub path: std::path::PathBuf,
    pub user: String,
    pub display: String,
    pub password: String,
    /// Vorhandene Schlüsseldatei oder Speicherort einer neuen (`create_keyfile`)
    pub keyfile: Option<std::path::PathBuf>,
    pub create_keyfile: bool,
    /// Eine vorhandene Datei an `path` ersetzen (nur nach Rückfrage)
    pub overwrite: bool,
    /// "Auf diesem PC merken"
    pub remember: bool,
}

impl NewDb {
    /// Schlüsseldatei, ein leerer Pfad zählt als keine.
    fn keyfile_path(&self) -> Option<&std::path::Path> {
        self.keyfile.as_deref().filter(|p| !p.as_os_str().is_empty())
    }

    /// Schlüsseldatei wie in `databases.json`, leer = keine.
    fn keyfile_setting(&self) -> String {
        self.keyfile_path().map(|k| k.display().to_string()).unwrap_or_default()
    }
}

/// Hängt `suffix` an einen Dateinamen (`x.rdpdb` -> `x.rdpdb-journal`).
fn with_suffix(p: &std::path::Path, suffix: &str) -> std::path::PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    s.into()
}

/// Räumt nach einem Fehler weg, was beim Anlegen einer Datenbank entstanden ist: Datenbankdatei
/// samt Journal, lokale Datei `local\<db_id>.db3` (mit `(Datenordner, db_id)`) und eine eben
/// erzeugte Schlüsseldatei. Alle Verbindungen dazu müssen schon zu sein. Gibt `err` zurück,
/// ergänzt um jede Datei, die sich nicht entfernen ließ.
fn discard_new_db(path: &std::path::Path, local: Option<(&std::path::Path, &str)>, keyfile: Option<&std::path::Path>, err: String) -> String {
    let mut files = vec![path.to_path_buf(), with_suffix(path, "-journal")];
    if let Some((dir, db_id)) = local {
        let db = dir.join("local").join(format!("{db_id}.db3"));
        files.extend(["-wal", "-shm"].map(|s| with_suffix(&db, s)));
        files.push(db);
    }
    files.extend(keyfile.map(|k| k.to_path_buf()));
    let left: Vec<String> = files.iter().filter(|f| f.exists() && std::fs::remove_file(f).is_err()).map(|f| f.display().to_string()).collect();
    if left.is_empty() {
        err
    } else {
        format!("{err}\n\n{}\n{}", t("Diese Dateien ließen sich nicht entfernen:", "These files could not be removed:"), left.join("\n"))
    }
}

/// Öffnet eine Datenbankdatei mit Konto, Kennwort, Schlüsseldatei und OTP-Code (leer = keiner),
/// dazu der Kontoschlüssel zum Merken. Läuft im Hintergrund-Thread der Anmeldung und in
/// `login_submit_blocking`.
fn open_file_with_login(file: &std::path::Path, user: &str, keyfile: &str, password: &str, otp: &str) -> Result<(crate::dbfile::file::DbFile, crate::dbfile::crypto::SecretKey), Fault> {
    let user = user.trim();
    if user.is_empty() {
        return Err(t("Bitte das Konto eingeben.", "Please enter the account.").into());
    }
    let keyfile = keyfile.trim();
    let hash = if keyfile.is_empty() { None } else { Some(crate::dbfile::file::keyfile_hash(std::path::Path::new(keyfile))?) };
    crate::dbfile::file::DbFile::open(file, user, &crate::dbfile::file::Login { password: password.to_string(), keyfile: hash, otp: otp.to_string() })
}

/// Öffnet eine Datenbank auf dem Server mit Konto, Kennwort, Schlüsseldatei und OTP-Code oder
/// Ticket (`pinned`: bestätigter Fingerabdruck, leer = keiner). Läuft im Hintergrund-Thread der
/// Anmeldung.
fn open_server_with_login(url: &str, pinned: &str, user: &str, keyfile: &str, password: &str, otp: crate::server::client::OtpInput, data_dir: &std::path::Path) -> crate::server::remote::Opened {
    use crate::server::remote::{Opened, RemoteStore};
    let user = user.trim();
    if user.is_empty() {
        return Opened::Failed(t("Bitte das Konto eingeben.", "Please enter the account.").into());
    }
    let keyfile = keyfile.trim();
    let hash = if keyfile.is_empty() { Ok(None) } else { crate::dbfile::file::keyfile_hash(std::path::Path::new(keyfile)).map(Some) };
    let login = match hash {
        Ok(keyfile) => crate::dbfile::file::Login { password: password.to_string(), keyfile, ..Default::default() },
        Err(e) => return Opened::Failed(e),
    };
    match crate::server::client::ServerTarget::parse(url) {
        Ok(target) => RemoteStore::open(target, pinned, user, crate::server::client::Secret::Login(login), otp, data_dir),
        Err(e) => Opened::Failed(e.into()),
    }
}

/// OTP-Code wie eingegeben, ohne Leerzeichen (Apps zeigen ihn oft als "123 456").
fn otp_code(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// `LaunchSpec::rdp_cfg` trägt danach, was für diese Verbindung gilt.
fn settle_rdp_cfg(spec: &mut LaunchSpec) {
    if let ProtoSettings::Rdp(s) = &spec.settings {
        s.apply_to(&mut spec.rdp_cfg);
    }
}

/// Server-Adresse `https://host:port` eines Eintrags (Schlüssel für Fingerabdrücke).
fn host_of(url: &str) -> Option<String> {
    crate::server::client::ServerTarget::parse(url).ok().map(|t| t.host_id())
}

/// Hinweis auf dem Anmeldebildschirm bei einem Server mit unbekanntem Zertifikat.
fn new_server_text() -> &'static str {
    t("Dieser Server ist neu. Bitte den Fingerabdruck prüfen und bestätigen.", "This server is new. Please check and confirm the fingerprint.")
}

/// Lokale Einstellung je Datenbank: wandernde Schlüssel, die noch nicht im Konto stehen
/// (Komma-Liste). Wandert selbst nie.
pub const ACCOUNT_PENDING: &str = "AccountPending";
/// Ruhe nach der letzten Änderung einer wandernden Einstellung, bevor sie ins Konto geht
const ACCOUNT_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
/// Lokaler Schalter (`Store::local_flag`) für den zugeklappten Favoritenabschnitt; gesetzt heißt
/// zu, ab Werk ist er offen.
pub const FAV_COLLAPSED: &str = "~favorites-collapsed";

/// Markierung in Fenstertitel und Statusleiste, solange eine Server-Datenbank nur lesend offen ist.
pub fn read_only_text() -> &'static str {
    t("(nur lesend, Server nicht erreichbar)", "(read-only, server not reachable)")
}

/// Hinweis auf dem Anmeldebildschirm, wenn der gemerkte Schlüssel nicht mehr passt.
fn bad_remembered() -> &'static str {
    t("Die gespeicherte Anmeldung passt nicht mehr. Bitte mit Kennwort anmelden.", "The saved sign-in is no longer valid. Please sign in with your password.")
}

/// Meldung, wenn der Server die Neuanmeldung während des Betriebs mit `BadLogin` ablehnt.
fn password_changed_text() -> &'static str {
    t(
        "Das Kennwort dieses Kontos wurde geändert, auf einem anderen PC oder von einem Administrator zurückgesetzt. Bitte die Datenbank neu öffnen und mit dem aktuellen Kennwort anmelden.",
        "The password of this account was changed, on another PC or reset by an administrator. Please open the database again and sign in with the current password.",
    )
}

/// Hinweis, wenn Rolle oder Status des Kontos in der Datei nicht zum signierten Protokoll passen.
fn role_downgraded_text() -> &'static str {
    t(
        "Rolle oder Status dieses Kontos in der Datenbankdatei passen nicht zum signierten Protokoll, die Datei wurde außerhalb des Programms geändert. Angemeldet als Leser.",
        "The role or status of this account in the database file does not match the signed log, the file was changed outside the program. Signed in as reader.",
    )
}

/// Zeigen beide Pfade auf dieselbe Datei? Ohne Groß- und Kleinschreibung (Windows), bei
/// vorhandenen Dateien auch über verschiedene Schreibweisen desselben Pfads.
fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
    norm(a) == norm(b)
}

/// Fehler einer Änderung am eigenen Konto: `BadLogin` heißt dort, das aktuelle Kennwort (oder
/// die Schlüsseldatei) stimmt nicht.
fn own_login_failed(e: Fault, with_keyfile: bool) -> String {
    if e.kind != Kind::BadLogin {
        e.text
    } else if with_keyfile {
        t("Das aktuelle Kennwort oder die Schlüsseldatei stimmt nicht.", "The current password or the key file is wrong.").into()
    } else {
        t("Das aktuelle Kennwort stimmt nicht.", "The current password is wrong.").into()
    }
}

/// Fehler beim Wechsel des eigenen Kennworts. Riss an einer Server-Datenbank dabei die Verbindung
/// ab (nicht `Kind::nothing_sent`), kann der Server das neue Kennwort schon übernommen haben: Hinweis wie
/// bei der Schlüsseldatei.
fn password_change_failed(e: Fault, remote: bool, with_keyfile: bool) -> String {
    if remote && !e.kind.nothing_sent() {
        return tf(
            "{}\n\nDer Server hat das neue Kennwort womöglich schon übernommen. Nach dem Wiederverbinden bitte zuerst mit dem neuen Kennwort anmelden, klappt das nicht, mit dem bisherigen.",
            "{}\n\nThe server may already have accepted the new password. After reconnecting please sign in with the new password first, if that fails with the previous one.",
            &[&e],
        );
    }
    own_login_failed(e, with_keyfile)
}

/// Ergebnis von `App::open_remembered`.
enum AutoOpen {
    /// Nichts gemerkt (oder die Datei ist keine Datenbank): normale Anmeldung
    No,
    /// Mit dem gemerkten Schlüssel geöffnet und umgeschaltet
    Opened,
    /// Der gemerkte Schlüssel passt nicht mehr (oder die Datei wurde getauscht) und ist gelöscht
    BadKey,
    /// Die Datei lehnt trotz passendem Schlüssel ab (Konto gesperrt, beschädigt):
    /// Anmeldebildschirm mit dieser Meldung, der Schlüssel bleibt
    Refused(String),
    /// Datei fehlt, ist gesperrt oder nicht zugänglich: Meldung, der Schlüssel bleibt
    Failed(String),
    /// Server-Datenbank: öffnet mit dem gemerkten Schlüssel im Hintergrund (Anmeldebildschirm
    /// mit gesperrter Eingabe)
    Pending,
}

/// Teil der Kontozeile mit wandernden AppSettings: seine Schlüssel und wo er in `Prefs` steht.
/// Lokal gespiegelt wird über `App::set_cfg_local`, wie `set_cfg` es ohne Konto täte.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AccountPart {
    /// Optionen (`dbreg::ACCOUNT_OPTION_KEYS`, `Prefs::options`)
    Options,
    /// Ansicht (`dbreg::ACCOUNT_VIEW_KEYS`, `Prefs::view`), lokal in `databases.json`
    View,
}

impl AccountPart {
    pub(crate) const ALL: &'static [AccountPart] = &[AccountPart::Options, AccountPart::View];

    pub(crate) fn keys(self) -> &'static [&'static str] {
        match self {
            AccountPart::Options => crate::dbreg::ACCOUNT_OPTION_KEYS,
            AccountPart::View => crate::dbreg::ACCOUNT_VIEW_KEYS,
        }
    }

    pub(crate) fn get(self, p: &crate::dbfile::prefs::Prefs) -> Option<&std::collections::BTreeMap<String, String>> {
        match self {
            AccountPart::Options => p.options.as_ref(),
            AccountPart::View => p.view.as_ref(),
        }
    }

    /// Name des Felds in der Kontozeile
    pub(crate) fn field(self) -> &'static str {
        match self {
            AccountPart::Options => "options",
            AccountPart::View => "view",
        }
    }

    /// Steht der Teil im Konto? Auch roh (neuere Fassung, `Prefs::kept_raw`): dann kein Umstieg.
    pub(crate) fn present(self, p: &crate::dbfile::prefs::Prefs) -> bool {
        self.get(p).is_some() || p.kept_raw(self.field())
    }

    pub(crate) fn get_mut(self, p: &mut crate::dbfile::prefs::Prefs) -> &mut Option<std::collections::BTreeMap<String, String>> {
        match self {
            AccountPart::Options => &mut p.options,
            AccountPart::View => &mut p.view,
        }
    }

    /// Teil, zu dem `key` gehört; `None`: bleibt am PC.
    pub(crate) fn of(key: &str) -> Option<AccountPart> {
        Self::ALL.iter().copied().find(|p| p.keys().contains(&key))
    }
}

/// Hinweis in der Statuszeile, wenn eine wandernde Einstellung nicht ins Konto kam.
fn account_local_text(err: &str) -> String {
    format!("{} ({err})", t("Änderung gilt vorerst nur an diesem PC", "Change applies only to this PC for now"))
}

/// Einstellungen aus `databases.json` (`GLOBAL_KEYS`: Menü Ansicht, Werkzeugleiste, Design, Sprache)
/// über die der Datenbank legen, nur im Speicher. So gelten sie vor der Anmeldung und ohne
/// Datenbank; nach der Anmeldung legt `apply_account_cfg` die Ansicht des Kontos darüber.
pub(crate) fn overlay_global(cfg: &mut HashMap<String, String>, reg: &crate::dbreg::Registry) {
    for &k in crate::dbreg::GLOBAL_KEYS {
        if let Some(v) = reg.ui.get(k) {
            cfg.insert(k.to_string(), v.clone());
        }
    }
}

/// Programmeinstellungen aus der Datenbank, fehlende mit Standardwerten ergänzt.
fn load_cfg(db: &dyn crate::store::Store) -> HashMap<String, String> {
    let mut cfg: HashMap<String, String> = db.all_settings().into_iter().collect();
    for (k, v) in crate::defaults::APP_DEFAULTS {
        if !cfg.contains_key(*k) {
            db.set_setting(k, v);
            cfg.insert(k.to_string(), v.to_string());
        }
    }
    if cfg.get("ScreenshotPath").is_none_or(|v| v.is_empty()) {
        let v = crate::defaults::default_screenshot_dir();
        db.set_setting("ScreenshotPath", &v);
        cfg.insert("ScreenshotPath".into(), v);
    }
    cfg
}

/// Liste für Bildschirmfotos: nur, wenn die Liste eines ausdrücklich gesetzten Datenordners nicht
/// leer ist (Foto des Anmeldebildschirms der aktiven) oder ohne Datenbank gestartet wird
/// (`REMOTEJECT_NODB`, Foto des Startbildschirms mit den zuletzt verwendeten). Sonst `None`: Foto mit
/// der Demo-Datenbank.
pub fn shot_registry() -> Option<crate::dbreg::Registry> {
    let nodb_shot = std::env::var_os("REMOTEJECT_NODB").is_some();
    std::env::var_os("REMOTEJECT_DATA")?;
    Some(crate::dbreg::Registry::load(&crate::winutil::data_dir())).filter(|r| nodb_shot || !r.list.is_empty())
}

/// Testschalter für Fotos: `REMOTEJECT_SET="Design=Dark;Language=en-US"` setzt Programmeinstellungen.
pub fn shot_settings() -> Vec<(String, String)> {
    let v = std::env::var("REMOTEJECT_SET").unwrap_or_default();
    v.split(';').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect()
}

/// Dateien der Demo-Datenbank im Temp-Ordner, weg beim Fallenlassen (nach der Datenbank selbst,
/// deshalb als letztes Feld von `App`).
pub struct DemoFiles {
    file: std::path::PathBuf,
    dir: std::path::PathBuf,
}

impl DemoFiles {
    fn remove(&self) {
        for f in [self.file.clone(), with_suffix(&self.file, "-journal")] {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for DemoFiles {
    fn drop(&mut self) {
        self.remove();
    }
}

impl App {
    /// Programm starten: erst ohne Datenbank (Platzhalter), dann öffnet `start` den aktiven Eintrag
    /// der Liste.
    pub fn new(ctx: &egui::Context, screenshot: Option<std::path::PathBuf>) -> Self {
        let mut app = Self::empty(ctx, screenshot);
        if app.screenshot.is_none() {
            if let Some(e) = app.db_reg.set_aside(&crate::winutil::data_dir()) {
                app.error(t("Liste der Datenbanken", "List of databases"), &e);
            }
        }
        app.start();
        app
    }

    /// Bildschirmfoto-Modus: Demo-Datenbank `<temp>\rdpm-demo-<pid>.rdpdb` mit schneller KDF,
    /// gefüllt mit `seed_demo`. Die Liste im Datenordner bleibt unberührt, die Dateien gehen beim
    /// Fallenlassen weg.
    pub fn demo(ctx: &egui::Context, screenshot: std::path::PathBuf) -> Self {
        let user = std::env::var("REMOTEJECT_DEMO_USER").ok().map(|u| u.trim().to_string()).filter(|u| !u.is_empty() && u != "admin");
        Self::demo_as(ctx, screenshot, user.as_deref())
    }

    /// Wie `demo`, angemeldet als `user` (eines der Konten aus `seed_demo`, Kennwort
    /// `DEMO_USER_PASSWORD`), `None` als Administrator. Klappt die Anmeldung nicht, bleibt es beim
    /// Administrator.
    pub(crate) fn demo_as(ctx: &egui::Context, screenshot: std::path::PathBuf, user: Option<&str>) -> Self {
        let mut app = Self::empty(ctx, Some(screenshot));
        let tmp = std::env::temp_dir();
        let demo = DemoFiles { file: tmp.join(format!("rdpm-demo-{}.rdpdb", std::process::id())), dir: tmp.join(format!("rdpm-demo-{}", std::process::id())) };
        // Reste eines früheren Laufs mit derselben Prozessnummer
        demo.remove();
        let login = crate::dbfile::file::Login { password: DEMO_PASSWORD.into(), keyfile: None, ..Default::default() };
        let store = crate::dbfile::file::DbFile::create(&demo.file, "Demo", "admin", "Admin", &login, crate::dbfile::crypto::KdfParams::minimum())
            .and_then(|file| crate::dbfile::local::LocalState::open(&demo.dir, &file.db_id()).map(|local| crate::dbfile::store::FileStore::new(file, local)));
        match store {
            Ok(store) => {
                seed_demo(&store);
                let (store, name): (Box<dyn crate::store::Store>, &str) = match user.map(|u| (u, demo_login(&demo, u))) {
                    Some((u, Ok(other))) => {
                        drop(store);
                        (Box::new(other), u)
                    }
                    Some((u, Err(e))) => {
                        eprintln!("Demo-Konto {u}: {e}");
                        (Box::new(store), "admin")
                    }
                    None => (Box::new(store), "admin"),
                };
                for (k, v) in shot_settings() {
                    store.set_setting(&k, &v);
                }
                app.db_reg = crate::dbreg::Registry::default();
                let i = app.db_reg.add(&demo.file, "Demo", name, "", &tmp);
                app.replace_db(i, store, None, false);
            }
            Err(e) => eprintln!("Demo-Datenbank: {e}"),
        }
        app.demo = Some(demo);
        app
    }

    /// Demo-Datenbank schließen und ihre Dateien löschen, für ein Ende ohne Drop
    /// (`process::exit` im Bildschirmfoto-Modus). Ohne Demo: nichts.
    pub fn remove_demo(&mut self) {
        if self.demo.is_some() {
            // Erst die Datenbank schließen, offene Dateien lassen sich unter Windows nicht löschen
            self.db = Box::new(crate::store::Empty);
            self.demo = None;
        }
    }

    /// Zustand ohne Datenbank: leerer Platzhalter, Liste aus `databases.json`, Ansicht und Layout
    /// wie zuletzt.
    fn empty(ctx: &egui::Context, screenshot: Option<std::path::PathBuf>) -> Self {
        let db = crate::store::Empty;
        let mut cfg = load_cfg(&db);
        let db_reg = if screenshot.is_none() { crate::dbreg::Registry::load(&crate::winutil::data_dir()) } else { shot_registry().unwrap_or_default() };
        // Ansicht (Design, Sprache ...) kommt vor der Anmeldung und ohne Datenbank aus
        // databases.json, vor allem anderen
        overlay_global(&mut cfg, &db_reg);
        if screenshot.is_some() {
            cfg.extend(shot_settings());
        }
        let look = choice(|k| cfg.get(k).cloned().unwrap_or_default());
        let pal = look.palette();
        let size = text_size(cfg.get("TextSize").map_or("", String::as_str));
        crate::i18n::set(cfg.get("Language").map_or("", String::as_str));
        let tree_width = cfg.get("TreeWidth").and_then(|v| v.parse().ok()).unwrap_or(232.0);
        let mut app = App {
            db: Box::new(db),
            pal,
            look,
            text_size: size,
            cfg,
            folders: Vec::new(),
            conns: Vec::new(),
            creds: Vec::new(),
            profiles: Vec::new(),
            apps: Vec::new(),
            keyseqs: Vec::new(),
            icons: Vec::new(),
            icon_tex: HashMap::new(),
            selected: None,
            search: String::new(),
            quick: String::new(),
            tabs: Vec::new(),
            active_tab: 0,
            tab_first: 0,
            dialogs: Vec::new(),
            new_dialogs: Vec::new(),
            info_cards: Vec::new(),
            relogin_count: 0,
            after: Vec::new(),
            status: String::new(),
            sessions: Sessions::new(ctx.clone()),
            host_hwnd: None,
            title_bar: Default::default(),
            about: Default::default(),
            tab_rect: None,
            frame_no: 0,
            ui_font: String::new(),
            screenshot: screenshot.map(|p| ScreenshotJob { path: p, ..Default::default() }),
            locked: false,
            lock_input: String::new(),
            lock_error: None,
            lock_keyfile: String::new(),
            tab_swap: false,
            last_swap: Instant::now(),
            last_reconnect_tick: Instant::now(),
            started: Instant::now(),
            popup_open: false,
            mouse_held: false,
            tree_drag: None,
            sections: Default::default(),
            rename: None,
            shot_menu: None,
            shot_design: false,
            shot_options: false,
            shot_due: None,
            protected: Default::default(),
            personal: None,
            policy: Default::default(),
            favorites: Default::default(),
            prefs: Default::default(),
            account_pending: Default::default(),
            account_due: None,
            account_sync_due: false,
            account_hint: None,
            selected_fav: false,
            fav_collapsed: false,
            rustdesk: Default::default(),
            remotehelp: Default::default(),
            remotehelp_ou: String::new(),
            remotehelp_secs: crate::remotehelp::every(None),
            superadmin: None,
            escrow_set: false,
            jump_shown: None,
            ctx: {
                #[cfg(windows)]
                let _ = crate::web::WAKE.set(ctx.clone());
                ctx.clone()
            },
            quit_confirmed: false,
            reg_failed: false,
            in_group: false,
            group_err: None,
            saves: Default::default(),
            jobs: Vec::new(),
            allowed_cmds: Default::default(),
            launching: Vec::new(),
            restart: Vec::new(),
            after_apps: HashMap::new(),
            pending_code: None,
            wts_server: String::new(),
            reconnect_ids: Vec::new(),
            ping_results: HashMap::new(),
            ping_rx: None,
            last_idle_check: Instant::now(),
            last_file_check: Instant::now(),
            tree_width,
            restore_mode: false,
            clipboard_conn: None,
            log_rev: 0,
            undo_delete: Vec::new(),
            undo_ids: 0,
            tree_focus: false,
            tree_checkboxes: false,
            checked: Default::default(),
            last_size_save: Instant::now(),
            tree_peek: false,
            tree_scroll: false,
            db_reg,
            switched: false,
            login: None,
            parked: HashMap::new(),
            kek: None,
            lock_epoch: 0,
            db_switches: 0,
            login_pending: None,
            confirmed_hosts: Default::default(),
            session_tickets: Default::default(),
            placeholder: true,
            start_done: false,
            update: Default::default(),
            demo: None,
        };
        // Testschalter für Fotos: REMOTEJECT_NODB=1 startet ohne Datenbank
        if app.screenshot.is_some() && std::env::var_os("REMOTEJECT_NODB").is_some() {
            app.db_reg.closed = true;
            // Gesperrt hinterlassene Liste: das Foto zeigt trotzdem den Startbildschirm
            app.db_reg.locked = None;
        }
        // Ohne echte Datenbank: Fenster und Baum wie zuletzt
        app.apply_saved_ui();
        app.look.apply(ctx);
        app
    }

    /// Start: aktiven Eintrag der Liste öffnen, gemerkt ohne Anmeldung, sonst den
    /// Anmeldebildschirm zeigen (ob die Datei eine Datenbank von Remoteject ist, meldet die
    /// Anmeldung). Zuletzt geschlossen oder leere Liste: Zustand ohne Datenbank; fehlt die Datei
    /// oder ist sie gesperrt, ebenso mit Meldung.
    pub fn start(&mut self) {
        if self.db_reg.closed {
            return;
        }
        let i = self.db_reg.active;
        let Some(e) = self.db_reg.list.get(i) else {
            self.db_reg.closed = true;
            return;
        };
        // Datenbank auf dem Server: ob sie erreichbar ist, zeigt das Öffnen im Hintergrund
        if e.is_server() {
            self.open_server_entry(i);
            return;
        }
        let file = e.file(&crate::winutil::data_dir());
        if !file.is_file() {
            self.error(t("Datenbank öffnen", "Open database"), &format!("{}\n{}", t("Die zuletzt benutzte Datenbank ist nicht erreichbar:", "The last used database is not reachable:"), file.display()));
            self.db_reg.closed = true;
            return;
        }
        match self.open_remembered(i) {
            AutoOpen::Opened | AutoOpen::Pending => {}
            AutoOpen::No => self.begin_login(i),
            AutoOpen::BadKey => self.begin_login_bad_key(i),
            AutoOpen::Refused(e) => self.begin_login_error(i, e),
            AutoOpen::Failed(e) => {
                self.error(t("Datenbank öffnen", "Open database"), &format!("{}\n{}\n\n{e}", t("Die zuletzt benutzte Datenbank lässt sich nicht öffnen:", "The last used database cannot be opened:"), file.display()));
                self.db_reg.closed = true;
            }
        }
    }

    // ---- Mehrere Datenbanken -----------------------------------------------------

    /// Anzeigename der aktiven Datenbank
    pub fn db_name(&self) -> String {
        if self.no_db() {
            return t("Keine Datenbank", "No database").into();
        }
        let n = self.cfg_str(crate::dbreg::NAME_KEY);
        if !n.trim().is_empty() {
            return n;
        }
        self.db_reg.list.get(self.db_reg.active).map(|e| e.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| "Standard".into())
    }

    /// Aktive Datenbank umbenennen (Name steht in der Datenbank, die Datei bleibt)
    pub fn rename_db(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        // Name steht verschlüsselt in der Datenbankdatei, Umbenennen dürfen nur Admins
        if let Some(file) = self.db.file() {
            if let Err(e) = file.rename(name) {
                self.error(t("Datenbank umbenennen", "Rename database"), &e);
                return false;
            }
            self.cfg.insert(crate::dbreg::NAME_KEY.to_string(), name.to_string());
        } else {
            self.set_cfg(crate::dbreg::NAME_KEY, name);
        }
        if let Some(e) = self.db_reg.list.get_mut(self.db_reg.active) {
            e.name = name.to_string();
        }
        self.save_reg();
        true
    }

    /// `databases.json` schreiben. Klappt es nicht, steht es in Logbuch und Statuszeile, dazu einmal
    /// (bis es wieder klappt) als Meldung.
    pub fn save_reg(&mut self) {
        if self.screenshot.is_some() {
            return;
        }
        match self.db_reg.save(&crate::winutil::data_dir()) {
            Ok(()) => self.reg_failed = false,
            Err(e) => {
                let text = format!("{}\n{e}", t("Die Liste der Datenbanken (databases.json) ließ sich nicht speichern, Änderungen daran gehen beim Beenden verloren.", "The list of databases (databases.json) could not be saved, changes to it are lost on exit."));
                self.log("Error", &text, "Remoteject.Database.List");
                if !std::mem::replace(&mut self.reg_failed, true) {
                    self.error(t("Liste der Datenbanken", "List of databases"), &text);
                }
            }
        }
    }

    /// Neue Datenbank anlegen (das Konto wird Admin), in die Liste aufnehmen und aktiv schalten.
    pub fn create_db(&mut self, req: &NewDb) -> Result<(), String> {
        self.refuse_while_locked()?;
        let (store, kek) = self.new_file_store(req)?;
        let name = req.name.trim();
        let dir = crate::winutil::data_dir();
        // Die Datei der gesperrten Datenbank ersetzt: die alte Datenbank gibt es nicht mehr
        if self.db_reg.locked.as_ref().is_some_and(|l| crate::dbreg::same_file(&l.file(&dir), &req.path)) {
            self.db_reg.locked = None;
        }
        let i = self.db_reg.add(&req.path, name, req.user.trim(), &req.keyfile_setting(), &dir);
        // Ein ersetzter Eintrag kann noch auf die Kennung der alten Datei zeigen
        self.set_remembered(i, &crate::store::FileOps::db_id(&store), req.remember.then_some(&kek));
        self.switch_db_to(i, Box::new(store), Some(kek), false);
        self.log("Info", &format!("{} -> {name}", t("Datenbank angelegt", "Database created")), "Remoteject.Database.Create");
        self.show_account_hint();
        Ok(())
    }

    /// Prüft die Angaben und legt Datenbankdatei, gewünschte Schlüsseldatei und lokale Datei an, ohne
    /// umzuschalten oder die Liste zu ändern. Scheitert etwas, bleibt nichts davon zurück. Gibt
    /// dazu den Kontoschlüssel zurück (zum Merken auf diesem PC).
    fn new_file_store(&self, req: &NewDb) -> Result<(crate::dbfile::store::FileStore, crate::dbfile::crypto::SecretKey), String> {
        let name = req.name.trim();
        let user = req.user.trim();
        if name.is_empty() {
            return Err(t("Bitte einen Namen eingeben.", "Please enter a name.").into());
        }
        if user.is_empty() {
            return Err(t("Bitte das Konto eingeben.", "Please enter the account.").into());
        }
        if req.password.is_empty() {
            return Err(t("Bitte ein Kennwort eingeben.", "Please enter a password.").into());
        }
        // Wie bei jedem Konto; Öffnen geht mit einem kürzeren von früher weiter
        crate::dbfile::accounts::check_password_len(&req.password)?;
        let dir = crate::winutil::data_dir();
        if req.path.exists() {
            if !req.overwrite {
                return Err(t("Die Datei gibt es schon.", "The file already exists.").into());
            }
            // Eine geöffnete Datenbank lässt sich nicht ersetzen (ohne offene ist `active` nur die
            // zuletzt aktive)
            if self.db_reg.find(&req.path, &dir).is_some_and(|i| (i == self.db_reg.active && !self.placeholder) || self.parked.contains_key(&i)) {
                return Err(t("Diese Datenbank ist gerade geöffnet und kann nicht ersetzt werden.", "This database is open and cannot be replaced.").into());
            }
        }
        let keyfile = req.keyfile.as_deref().filter(|p| !p.as_os_str().is_empty());
        if keyfile.is_some_and(|k| crate::dbreg::same_file(k, &req.path)) {
            return Err(t("Schlüsseldatei und Datenbank müssen verschiedene Dateien sein.", "Key file and database must be different files.").into());
        }
        if req.create_keyfile {
            let Some(k) = keyfile else {
                return Err(t("Bitte einen Speicherort für die Schlüsseldatei wählen.", "Please choose where to save the key file.").into());
            };
            // Nie eine vorhandene Schlüsseldatei überschreiben, an ihr hängen vielleicht andere Konten
            if k.exists() {
                return Err(t("Die Schlüsseldatei gibt es schon. Bitte einen anderen Namen wählen oder sie als vorhandene Schlüsseldatei angeben.", "The key file already exists. Please choose another name or select it as an existing key file.").into());
            }
            crate::dbfile::file::create_keyfile(k)?;
        }
        // Eine eben erzeugte Schlüsseldatei gehört bei einem Fehler zu keiner Datenbank: wieder weg
        let new_keyfile = keyfile.filter(|_| req.create_keyfile);
        // Eine halb angelegte Datenbankdatei nur entfernen, wenn vorher keine Datei dort lag
        let existed = req.path.exists();
        let display = if req.display.trim().is_empty() { user } else { req.display.trim() };
        let created = keyfile.map(crate::dbfile::file::keyfile_hash).transpose().and_then(|hash| {
            let login = crate::dbfile::file::Login { password: req.password.clone(), keyfile: hash, ..Default::default() };
            // Argon2 in Tests mit der Untergrenze, damit die Suite flott bleibt
            let kdf = if cfg!(test) { crate::dbfile::crypto::KdfParams::minimum() } else { crate::dbfile::crypto::KdfParams::default() };
            crate::dbfile::file::DbFile::create_kek(&req.path, name, user, display, &login, kdf)
        });
        let (file, kek) = match created {
            Ok(f) => f,
            Err(e) => {
                if existed {
                    if let Some(k) = new_keyfile {
                        let _ = std::fs::remove_file(k);
                    }
                    return Err(e.text);
                }
                return Err(discard_new_db(&req.path, None, new_keyfile, e.text));
            }
        };
        let db_id = file.db_id();
        match crate::dbfile::local::LocalState::open(&dir, &db_id) {
            Ok(local) => Ok((crate::dbfile::store::FileStore::new(file, local), kek)),
            Err(e) => {
                drop(file);
                Err(discard_new_db(&req.path, Some((&dir, &db_id)), new_keyfile, e.text))
            }
        }
    }

    /// Vorhandene Datenbankdatei öffnen: in die Liste aufnehmen und den Anmeldebildschirm zeigen.
    /// Eine Datei in einem anderen Format (etwa `.db3` einer alten Version) wird abgelehnt.
    pub fn open_db_file(&mut self, file: &std::path::Path) -> Result<(), String> {
        let dir = crate::winutil::data_dir();
        if let Some(i) = self.db_reg.find(file, &dir) {
            return self.switch_db(i);
        }
        self.refuse_while_locked()?;
        if !crate::dbfile::file::is_db_file(file) {
            return Err(format!("{}\n{}", t("Das ist keine Remoteject-Datenbank.", "This is not a Remoteject database."), file.display()));
        }
        // Der Name steht verschlüsselt in der Datei, bis zur Anmeldung gilt der Dateiname
        let i = self.db_reg.add(file, &crate::dbreg::default_name(file), "", "", &dir);
        self.save_reg();
        self.switch_db(i)
    }

    /// Auf Eintrag `i` der Liste umschalten, nie vom Sperrbildschirm aus.
    pub fn switch_db(&mut self, i: usize) -> Result<(), String> {
        self.refuse_while_locked()?;
        // Ohne offene Datenbank (Platzhalter, auch während einer Anmeldung von dort aus) ist
        // `active` nur die zuletzt aktive: sie wird geöffnet
        if i == self.db_reg.active && !self.placeholder {
            return Ok(());
        }
        // Erst fertig speichern; scheitert das, bleibt die bisherige offen
        if self.saving_busy() {
            self.when_saved(false, move |app| crate::dialogs::database::switch_to(app, i));
            return Ok(());
        }
        // Angemeldete Datenbank: ohne neue Anmeldung zurück, nach zwischenzeitlichem Sperren
        // aber gesperrt
        if let Some((db, epoch, kek)) = self.parked.remove(&i) {
            let relock = epoch != self.lock_epoch;
            self.switch_db_to(i, db, kek, relock);
            // Ein offener Pflichtwechsel gilt auch nach dem Umschalten (gesperrt: nach `unlock`)
            if !relock {
                self.after_login();
            }
            // Eine geparkte Server-Datenbank hat eine Weile nicht abgefragt
            self.poll_remote(true);
            return Ok(());
        }
        let Some(e) = self.db_reg.list.get(i) else { return Err("?".into()) };
        if e.is_server() {
            self.open_server_entry(i);
            return Ok(());
        }
        let file = e.file(&crate::winutil::data_dir());
        if !file.is_file() {
            return Err(format!("{}\n{}", t("Die Datei gibt es nicht mehr:", "The file no longer exists:"), file.display()));
        }
        // Gemerkt: ohne Anmeldung. Sonst bleibt die bisherige Datenbank offen, bis die Anmeldung gelingt
        match self.open_remembered(i) {
            AutoOpen::Opened | AutoOpen::Pending => Ok(()),
            AutoOpen::No => {
                self.begin_login(i);
                Ok(())
            }
            AutoOpen::BadKey => {
                self.begin_login_bad_key(i);
                Ok(())
            }
            AutoOpen::Refused(e) => {
                self.begin_login_error(i, e);
                Ok(())
            }
            AutoOpen::Failed(e) => Err(format!("{}\n{}\n\n{e}", t("Die Datenbank lässt sich nicht öffnen:", "The database cannot be opened:"), file.display())),
        }
    }

    /// Datenbank aus der Liste nehmen; die Datei bleibt liegen, ein gemerkter Schlüssel nicht.
    pub fn forget_db(&mut self, i: usize) -> bool {
        if self.refuse_while_locked().is_err() || !self.db_reg.removable(i) {
            return false;
        }
        // Vermerkte Kennung, dazu die der geparkten Datenbank oder (ohne Anmeldung) der Datei
        let id = self.parked.get(&i).and_then(|(db, _, _)| db.file().map(|f| f.db_id())).or_else(|| {
            let e = self.db_reg.list.get(i)?;
            crate::dbfile::file::peek_db_id(&e.file(&crate::winutil::data_dir())).ok()
        });
        self.forget_entry_key(i, id.as_deref());
        let path = self.db_reg.list.get(i).map(|e| e.path.clone());
        let url = self.db_reg.list.get(i).map(|e| e.url.clone()).filter(|u| !u.is_empty());
        // Eine angemeldete geparkte Datenbank geht damit zu: vorher sichern wie beim Beenden
        if let Some((db, _, _)) = self.parked.get(&i).filter(|_| self.screenshot.is_none()) {
            crate::backup::auto_backup_store(&**db, &crate::backup::parked_name(self, i, &**db));
        }
        let ok = self.db_reg.remove(i);
        if ok {
            // Die gesperrte Datenbank (nicht offen, sonst ginge Entfernen nicht) weg: Sperre weg
            if self.db_reg.locked.as_ref().is_some_and(|l| Some(&l.path) == path.as_ref() || Some(&l.db_id) == id.as_ref()) {
                self.db_reg.locked = None;
            }
            // Geparkte Datenbanken hängen am Index
            self.parked.remove(&i);
            self.parked = std::mem::take(&mut self.parked).into_iter().map(|(k, v)| (if k > i { k - 1 } else { k }, v)).collect();
            // Cache-Kopie und Rückspiel-Stand gehören zum Eintrag (erst nach dem Schließen oben,
            // eine offene Datei lässt sich unter Windows nicht löschen)
            if let Some(url) = url {
                let dir = crate::winutil::data_dir();
                let cache = crate::server::remote::cache_path(&dir, &url);
                for f in [with_suffix(&cache, "-journal"), cache, crate::server::remote::stand_path(&dir, &url)] {
                    if f.exists() {
                        if let Err(e) = std::fs::remove_file(&f) {
                            self.log("Warning", &format!("{} {}: {e}", t("Datei lässt sich nicht löschen:", "File cannot be deleted:"), f.display()), "Remoteject.Database.Forget");
                        }
                    }
                }
            }
            self.save_reg();
        }
        ok
    }

    // ---- Anmeldung ---------------------------------------------------------

    /// Anmeldebildschirm für Eintrag `i` zeigen (Konto und Schlüsseldatei aus der Liste).
    /// "Auf diesem PC merken" ist an, wenn an diesem PC gemerkt (Schlüssel in `remember.json`),
    /// beim ersten Mal (noch kein Konto) oder wenn die Sperre genau diesen gemerkten Eintrag nennt
    /// (beim Sperren weggenommen). `remembered_id` allein reicht nicht: es wandert mit
    /// `databases.json` auf andere PCs.
    fn begin_login(&mut self, i: usize) {
        let Some(e) = self.db_reg.list.get(i) else { return };
        let dir = crate::winutil::data_dir();
        let locked_here = self.db_reg.locked.as_ref().is_some_and(|l| e.remembered_id.as_deref() == Some(l.db_id.as_str()) && crate::dbreg::same_file(&l.file(&dir), &e.file(&dir)));
        // Eine Server-Datenbank bringt ihr Konto aus dem Dialog mit: beim ersten Mal ist sie noch nie geöffnet
        let remember = e.user.trim().is_empty()
            || (e.is_server() && e.last_used == 0)
            || locked_here
            || crate::dbfile::file::peek_db_id(&e.file(&dir)).is_ok_and(|id| crate::dbfile::remember::Remembered::load().has(&id, &e.user));
        self.login = Some(LoginState {
            index: i,
            user: e.user.clone(),
            keyfile: e.keyfile.clone(),
            password: String::new(),
            error: None,
            remember,
            auto: false,
            otp: String::new(),
            need_otp: false,
            focus_otp: false,
            kek: None,
        });
        self.login_pending = None;
        self.locked = true;
    }

    /// Anmeldebildschirm, nachdem der gemerkte Schlüssel nicht gepasst hat: mit Hinweis, das
    /// Kästchen bleibt an.
    fn begin_login_bad_key(&mut self, i: usize) {
        self.begin_login(i);
        if let Some(l) = self.login.as_mut() {
            l.error = Some(bad_remembered().into());
            l.remember = true;
        }
    }

    /// Anmeldebildschirm mit einer Meldung, etwa wenn die Datei den gemerkten Schlüssel zwar
    /// annimmt, das Konto aber ablehnt.
    fn begin_login_error(&mut self, i: usize, error: String) {
        self.begin_login(i);
        if let Some(l) = self.login.as_mut() {
            l.error = Some(error);
        }
    }

    /// Eintrag `i` mit dem gemerkten Schlüssel öffnen und umschalten. Gelöscht wird der Schlüssel
    /// nur, wenn er sich hier nicht entpacken lässt, die Kontoschlüssel der Datei nicht öffnet
    /// oder die Datei eine andere Kennung hat als beim Merken (getauscht). Fehlt die Datei oder
    /// ist sie gesperrt, bleibt er und es gibt eine Meldung; lehnt die Datei sonst ab, kommt der
    /// Anmeldebildschirm mit der Meldung.
    /// Bei einer Datenbank auf dem Server steht die Kennung in der Cache-Kopie; ohne sie gibt es
    /// nichts zu prüfen (normale Anmeldung). Geöffnet wird dann im Hintergrund (`Pending`).
    fn open_remembered(&mut self, i: usize) -> AutoOpen {
        let Some(e) = self.db_reg.list.get(i) else { return AutoOpen::No };
        let (file, user, recorded, server) = (e.file(&crate::winutil::data_dir()), e.user.trim().to_string(), e.remembered_id.clone(), e.is_server());
        if user.is_empty() || (server && !file.is_file()) {
            return AutoOpen::No;
        }
        let id = match crate::dbfile::file::peek_db_id(&file) {
            Ok(id) => id,
            // Fehlt oder gesperrt: ob gemerkt, ist ohne Kennung nicht zu sagen, anmelden ginge so
            // oder so nicht
            Err(e) if e.kind == Kind::Unavailable => return AutoOpen::Failed(e.text),
            // Keine Datenbank oder beschädigt: das meldet die Anmeldung
            Err(_) => return AutoOpen::No,
        };
        // Datei getauscht: der gemerkte Schlüssel gehört zu einer anderen Datenbank
        if let Some(old) = recorded.filter(|old| *old != id) {
            let had = crate::dbfile::remember::Remembered::load().has(&old, &user);
            self.forget_entry_key(i, None);
            self.save_reg();
            if had {
                return AutoOpen::BadKey;
            }
        }
        let remembered = crate::dbfile::remember::Remembered::load();
        // Gesperrt (beendet oder abgeschossen): bis zur nächsten Anmeldung mit Kennwort öffnet keine
        // Datenbank mit dem gemerkten Schlüssel, auch die gesperrte nicht. Der Schlüssel bleibt.
        if !remembered.has(&id, &user) || self.db_reg.locked.is_some() {
            return AutoOpen::No;
        }
        let Some(kek) = remembered.get(&id, &user) else {
            // Anderer PC oder Windows-Benutzer, beschädigter Eintrag
            self.forget_entry_key(i, Some(&id));
            self.save_reg();
            return AutoOpen::BadKey;
        };
        if server {
            self.begin_login(i);
            if let Some(l) = self.login.as_mut() {
                l.auto = true;
                // Fragt der Server nach dem OTP-Code, reicht danach der Code allein
                l.kek = Some(kek.clone());
            }
            let job = self.server_kek_job(i, kek, String::new());
            self.spawn_login(job);
            return AutoOpen::Pending;
        }
        let f = match crate::dbfile::file::DbFile::open_with_kek(&file, &user, &kek) {
            Ok(f) => f,
            Err(e) if e.kind == Kind::BadLogin => {
                self.forget_entry_key(i, Some(&id));
                self.save_reg();
                return AutoOpen::BadKey;
            }
            Err(e) if e.kind == Kind::Unavailable => return AutoOpen::Failed(e.text),
            Err(e) => return AutoOpen::Refused(e.text),
        };
        match self.open_local(f) {
            Ok(store) => {
                // Startaktionen beim ersten Mal übernimmt `replace_db`
                self.switch_db_to(i, Box::new(store), Some(kek), false);
                self.after_login();
                self.note_locked_personal();
                AutoOpen::Opened
            }
            Err(e) => AutoOpen::Refused(e),
        }
    }

    /// Lokale Datei (Nutzungsdaten je Person) zur angemeldeten Datei öffnen.
    fn open_local(&self, file: crate::dbfile::file::DbFile) -> Result<crate::dbfile::store::FileStore, String> {
        match crate::dbfile::local::LocalState::open(&crate::winutil::data_dir(), &file.db_id()) {
            Ok(local) => Ok(crate::dbfile::store::FileStore::new(file, local)),
            Err(e) => Err(format!("{}\n{e}", t("Die lokale Datei der Datenbank lässt sich nicht öffnen:", "The local file of the database cannot be opened:"))),
        }
    }

    /// Kontoschlüssel für Datenbank `db_id` und Konto `user` merken (`Some`) oder vergessen
    /// (`None`). Im Bildschirmfoto-Modus nichts, wie bei `databases.json`. `true`: jetzt gemerkt.
    fn remember_key(&self, db_id: &str, user: &str, kek: Option<&crate::dbfile::crypto::SecretKey>) -> bool {
        match self.write_key(db_id, user, kek) {
            Ok(now) => now,
            Err(e) => {
                eprintln!("remember.json: {e}");
                false
            }
        }
    }

    /// Kern von `remember_key`, mit dem Fehler beim Schreiben von `remember.json`.
    fn write_key(&self, db_id: &str, user: &str, kek: Option<&crate::dbfile::crypto::SecretKey>) -> Result<bool, String> {
        if self.screenshot.is_some() {
            return Ok(false);
        }
        let mut r = crate::dbfile::remember::Remembered::load();
        let changed = match kek {
            Some(k) => r.set(db_id, user, k),
            None => r.remove(db_id, user),
        };
        if changed {
            r.save()?;
        }
        Ok(changed && kek.is_some())
    }

    /// Eintrag `i` merken (`Some`) oder vergessen (`None`), unter seinem Konto; die Liste vermerkt
    /// die Kennung (gespeichert wird beim Aufrufer). Ein Schlüssel unter einer anderen vermerkten
    /// Kennung geht dabei weg.
    fn set_remembered(&mut self, i: usize, db_id: &str, kek: Option<&crate::dbfile::crypto::SecretKey>) {
        let Some(e) = self.db_reg.list.get(i) else { return };
        let (user, old) = (e.user.trim().to_string(), e.remembered_id.clone());
        if let Some(old) = old.filter(|o| o != db_id) {
            self.remember_key(&old, &user, None);
        }
        let now = match kek {
            Some(k) => self.remember_key(db_id, &user, Some(k)),
            None => {
                self.remember_key(db_id, &user, None);
                false
            }
        };
        self.db_reg.list[i].remembered_id = now.then(|| db_id.to_string());
    }

    /// Gemerkten Schlüssel von Eintrag `i` vergessen: unter der vermerkten Kennung und unter
    /// `db_id`, falls bekannt (gespeichert wird beim Aufrufer). Das OTP-Ticket geht mit, auch das
    /// aus dieser Sitzung.
    fn forget_entry_key(&mut self, i: usize, db_id: Option<&str>) {
        let Some(e) = self.db_reg.list.get_mut(i) else { return };
        let user = e.user.trim().to_string();
        let mut ids: Vec<String> = e.remembered_id.take().into_iter().collect();
        ids.extend(db_id.map(String::from).filter(|id| !ids.contains(id)));
        for id in ids {
            self.remember_key(&id, &user, None);
        }
        if let Some(k) = self.ticket_key(i) {
            self.session_tickets.remove(&k);
        }
    }

    /// Schlüssel von `session_tickets` für Eintrag `i`: Server-Adresse und Konto (ohne
    /// Groß/Klein). `None` bei einer Datei oder ohne Konto.
    fn ticket_key(&self, i: usize) -> Option<String> {
        let e = self.db_reg.list.get(i).filter(|e| e.is_server())?;
        let user = e.user.trim().to_lowercase();
        (!user.is_empty()).then(|| format!("{}\n{user}", e.url))
    }

    /// OTP-Ticket für die nächste Anmeldung an Eintrag `i`: aus dieser Sitzung, sonst gemerkt aus
    /// `remember.json` (Kennung aus der Cache-Kopie).
    fn entry_ticket(&self, i: usize) -> Option<String> {
        if let Some(t) = self.ticket_key(i).and_then(|k| self.session_tickets.get(&k)) {
            return Some(t.clone());
        }
        let e = self.db_reg.list.get(i).filter(|e| e.is_server())?;
        let id = crate::dbfile::file::peek_db_id(&e.file(&crate::winutil::data_dir())).ok()?;
        crate::dbfile::remember::Remembered::load().ticket(&id, &e.user)
    }

    /// OTP-Ticket von Eintrag `i` (Datenbank `db_id`) festhalten (`Some`) oder vergessen
    /// (`None`): für die Sitzung immer, in `remember.json` nur, wenn der Schlüssel dort gemerkt
    /// ist. Im Bildschirmfoto-Modus nur im Speicher.
    fn store_ticket(&mut self, i: usize, db_id: &str, ticket: Option<String>) {
        let Some(k) = self.ticket_key(i) else { return };
        match &ticket {
            Some(t) => self.session_tickets.insert(k, t.clone()),
            None => self.session_tickets.remove(&k),
        };
        if self.screenshot.is_some() {
            return;
        }
        let user = self.db_reg.list[i].user.trim().to_string();
        let mut r = crate::dbfile::remember::Remembered::load();
        if r.set_ticket(db_id, &user, ticket.as_deref()) {
            if let Err(e) = r.save() {
                eprintln!("remember.json: {e}");
            }
        }
    }

    /// Eintrag `i` (Datenbank auf dem Server) öffnen: mit dem gemerkten Schlüssel im Hintergrund,
    /// sonst der Anmeldebildschirm. Bis das gelingt, bleibt die bisherige Datenbank offen.
    pub fn open_server_entry(&mut self, i: usize) {
        match self.open_remembered(i) {
            AutoOpen::Opened | AutoOpen::Pending => {}
            AutoOpen::No => self.begin_login(i),
            AutoOpen::BadKey => self.begin_login_bad_key(i),
            AutoOpen::Refused(e) | AutoOpen::Failed(e) => self.begin_login_error(i, e),
        }
    }

    /// Datei > Datenbank auf Server öffnen: Eintrag aufnehmen (eine schon bekannte Adresse bleibt
    /// ihr Eintrag) und öffnen wie aus der Liste.
    pub fn add_server_db(&mut self, url: &str, name: &str, user: &str) -> Result<(), String> {
        self.refuse_while_locked()?;
        let i = match self.db_reg.list.iter().position(|e| e.url == url) {
            Some(i) => i,
            None => self.db_reg.add_server(url, name, user),
        };
        self.save_reg();
        self.switch_db(i)
    }

    /// Darf das angemeldete Konto Inhalte ändern (Ordner, Verbindungen, Anmeldedaten, Einstellungen)?
    /// Administratoren und Bearbeiter, nicht offline (Cache-Kopie nur lesend). Ohne Recht ist alles
    /// Schreibende ausgegraut und Bearbeiten-Dialoge zeigen nur an; der Speicher prüft trotzdem.
    pub fn can_edit(&self) -> bool {
        !self.read_only() && self.db.file().is_some_and(|f| f.me().role.can_edit())
    }

    /// Darf das angemeldete Konto in diesem Ordner ändern (Inhalte darin, Neues darin, ihn selbst)?
    /// Wie `can_edit`, dazu im geschützten Bereich der Ring, für Nicht-Administratoren mit "darf
    /// ändern". Leer heißt Wurzel (Bereich ab Werk). Für eine Verbindung zählt ihr Ordner, für
    /// Zugangsdaten und Einstellungen ihr Bereich.
    pub fn can_edit_in(&self, folder_id: &str) -> bool {
        let folder = if folder_id.is_empty() { ROOT_FOLDER } else { folder_id };
        // Die Rolle prüft der Speicher: Leser dürfen im eigenen persönlichen Bereich ändern
        !self.read_only() && self.db.file().is_some_and(|f| f.can_edit_in(folder))
    }

    /// Darf das angemeldete Konto die Hyper-V-Übersicht einstellen, Externe Anwendungen, Tastenfolgen,
    /// Symbole und den Namen der Datenbank ändern? Nur Administratoren, nicht offline.
    pub fn is_admin(&self) -> bool {
        !self.read_only() && self.db.file().is_some_and(|f| f.me().role == crate::dbfile::file::Role::Admin)
    }

    /// Darf das angemeldete Konto Kennwörter an dieser Stelle sehen (Ordner einer Verbindung,
    /// Bereich von Zugangsdaten)? Administratoren immer, auch offline, Bearbeiter nach der Richtlinie
    /// der Datenbank, Leser nur im eigenen persönlichen Bereich. Sonst bleiben Kennwortfelder leer
    /// (ein Bearbeiter kann ein neues eintragen), und kein
    /// Kennwort geht in eine Befehlszeile oder eine externe Anwendung (Leser-Sperre, Entwurf
    /// 6.8). Benutzen dürfen sie es trotzdem.
    pub fn may_reveal_in(&self, folder_id: &str) -> bool {
        use crate::dbfile::file::Role;
        let team = self.db.file().is_some_and(|f| match f.me().role {
            Role::Admin => true,
            Role::Editor => self.policy.reveal,
            Role::Reader => false,
        });
        team || self.in_personal(folder_id)
    }

    /// Sperrt die Richtlinie, die eigene Anmeldung zu ändern? Dann der Grund. Was bei der Anmeldung
    /// verlangt wird (`must_change`, fehlende Faktoren), geht trotzdem.
    pub fn login_blocked(&self) -> Option<&'static str> {
        let admin = self.db.file().is_some_and(|f| f.me().role == crate::dbfile::file::Role::Admin);
        (!admin && !self.policy.own_login).then(|| t("Von der Richtlinie der Datenbank gesperrt", "Blocked by the policy of the database"))
    }

    /// Liegt der Ordner im eigenen persönlichen Bereich (er selbst eingeschlossen)? Nach dem
    /// Stand von `reload_all`, auch für Ordner, die seitdem darin angelegt wurden.
    pub fn in_personal(&self, folder_id: &str) -> bool {
        self.personal.as_deref().is_some_and(|p| self.ancestors(folder_id).iter().any(|f| same_id(&f.id, p)))
    }

    /// Übernommener Bereich (`taken_over`), in dem der Ordner liegt (er selbst eingeschlossen).
    pub fn taken_over_root(&self, folder_id: &str) -> Option<&Folder> {
        self.ancestors(folder_id).into_iter().find(|f| f.taken_over)
    }

    /// Ist der Ordner der eigene persönliche Bereich selbst?
    pub fn is_personal_root(&self, folder_id: &str) -> bool {
        self.personal.as_deref().is_some_and(|p| same_id(p, folder_id))
    }

    /// Datei > Auf Server umziehen bedienbar: eine Datenbankdatei ist offen, angemeldet als Admin.
    pub fn can_move_to_server(&self) -> bool {
        self.db_ready() && self.db.remote().is_none() && self.db.file().is_some_and(|f| f.me().role == crate::dbfile::file::Role::Admin)
    }

    /// Datei > Auf Server umziehen: die offene Datenbankdatei als `name` auf den Server `addr`
    /// hochladen (Einrichtungscode `init_token`, `pinned`: bestätigter Fingerabdruck, leer =
    /// keiner) und ihren Eintrag auf den Server umstellen. Geöffnet wird sie mit dem
    /// Kontoschlüssel der Anmeldung, ohne neues Anmelden; die bisherige Datei bleibt unverändert
    /// liegen. `Err` heißt: nichts geändert (Name vergeben, falscher Code, Server weg). Lässt sich
    /// die Datenbank nach dem Hochladen nicht öffnen, ist sie trotzdem umgezogen: Meldung, und
    /// sie geht zu (`Ok`, der Dialog ist mit dem Schließen schon weg, die Meldung kommt von hier).
    /// Der Puffer der wandernden Einstellungen geht vor dem Hochladen in die Datei, sonst landete
    /// er erst über `release_db` in der zurückgelassenen.
    pub fn move_to_server(&mut self, addr: &str, name: &str, init_token: &str, pinned: &str) -> Result<(), String> {
        use crate::server::remote::{cache_path, Opened, RemoteStore};
        let title = t("Auf Server umziehen", "Move to server");
        if !self.can_move_to_server() {
            return Err(t("Umziehen geht nur mit einer geöffneten Datenbankdatei, angemeldet als Administrator.", "Only an open database file can be moved, signed in as administrator.").into());
        }
        let target = crate::server::client::ServerTarget::parse(&format!("{}/db/{}", addr.trim().trim_end_matches('/'), name.trim()))?;
        let url = target.url();
        if self.db_reg.list.iter().any(|e| e.url == url) {
            return Err(t("Diese Datenbank auf dem Server steht schon in der Liste.", "This database on the server is already in the list.").into());
        }
        self.flush_account();
        let (Some(ops), Some(kek)) = (self.db.file(), self.kek.clone()) else { return Err(t("Keine Datenbank geöffnet.", "No database open.").into()) };
        // Ein Server bis 1.3.3 ließe ein pausiertes Konto herein
        if ops.users().iter().any(|u| u.state == crate::dbfile::file::AccountState::Paused) && !crate::server::client::HttpRemote::can_pause(&target, pinned)? {
            return Err(crate::server::remote::no_pause_text().into());
        }
        let (old, user) = (ops.path().to_path_buf(), ops.me().username);
        let dir = crate::winutil::data_dir();
        let cache = cache_path(&dir, &url);
        // Neben der Cache-Kopie, damit sie sich nachher dorthin umbenennen lässt
        let tmp = cache.with_file_name(format!("{}.tmp", uuid::Uuid::new_v4()));
        let drop_tmp = || {
            for f in [tmp.clone(), with_suffix(&tmp, "-journal")] {
                let _ = std::fs::remove_file(f);
            }
        };
        let uploaded = std::fs::create_dir_all(dir.join("cache"))
            .map_err(|e| Fault::from(format!("{}: {e}", dir.join("cache").display())))
            .and_then(|_| ops.vacuum_into(&tmp))
            .and_then(|_| crate::server::client::HttpRemote::upload_new(&target, pinned, init_token, &tmp, false));
        let rev = match uploaded {
            Ok(rev) => rev,
            Err(e) => {
                drop_tmp();
                return Err(e.text);
            }
        };
        // Ab hier liegt die Datenbank auf dem Server. Ohne Cache-Kopie holt das Öffnen sie gleich
        // wieder, es fehlt nur der Rückfall auf "nur lesend", falls der Server jetzt wegfällt.
        if let Err(e) = crate::server::remote::adopt_upload(&dir, &url, &tmp, &user, &kek, &rev) {
            self.log("Warning", &e, "Remoteject.Database.MoveToServer");
            drop_tmp();
        }
        let host = target.host_id();
        // Der Fingerabdruck hat getragen: gespeichert wie nach einer gelungenen Anmeldung
        self.confirmed_hosts.remove(&host);
        if !pinned.is_empty() {
            self.db_reg.known_hosts.entry(host).or_insert_with(|| pinned.to_string());
        }
        let i = self.db_reg.active;
        if let Some(e) = self.db_reg.list.get_mut(i) {
            e.url = url.clone();
            e.path = cache_path(std::path::Path::new(""), &url).display().to_string();
        }
        self.save_reg();
        self.log("Info", &format!("{} -> {url}", t("Datenbank auf den Server umgezogen", "Database moved to the server")), "Remoteject.Database.MoveToServer");
        match RemoteStore::open(target, pinned, &user, crate::server::client::Secret::Kek(kek.clone()), crate::server::client::OtpInput::default(), &dir) {
            Opened::Online(s, kek) | Opened::Offline(s, kek) => {
                // Die bisherige Datei wird nicht geparkt: der Eintrag zeigt jetzt auf den Server
                self.release_db();
                self.replace_db(i, Box::new(s), Some(kek), false);
            }
            // Konto mit OTP: der Server kennt das Geheimnis noch nicht (`otp_server` fehlt), also
            // prüft die Anmeldung den Code und verpackt danach für den Server. Umgezogen ist die
            // Datenbank schon: Anmeldebildschirm, der nur noch den Code will.
            Opened::Failed(e) if e.kind == Kind::NeedOtp => {
                self.close_db();
                self.begin_login(i);
                if let Some(l) = self.login.as_mut() {
                    l.kek = Some(kek);
                    l.need_otp = true;
                    l.focus_otp = true;
                    l.error = Some(t("Bitte den OTP-Code eingeben.", "Please enter the OTP code.").into());
                }
            }
            Opened::Failed(e) => {
                self.close_db();
                let head = t("Die Datenbank liegt jetzt auf dem Server, ließ sich aber nicht öffnen. Sie steht in der Datenbankliste.", "The database is now on the server but could not be opened. It is in the database list.");
                self.error(title, &format!("{head}\n{}\n\n{e}", tf("Die bisherige Datei bleibt unverändert liegen: {}", "The previous file stays unchanged: {}", &[&old.display().to_string()])));
                return Ok(());
            }
        }
        self.info(
            title,
            &tf(
                "Die Datenbank liegt jetzt auf dem Server. Die bisherige Datei bleibt unverändert liegen: {}. Änderungen dort landen nicht mehr auf dem Server.",
                "The database is now on the server. The previous file stays unchanged: {}. Changes made there no longer reach the server.",
                &[&old.display().to_string()],
            ),
        );
        Ok(())
    }

    /// Bestätigter Fingerabdruck für die Server-Adresse `url`: gespeichert oder in dieser Sitzung
    /// bestätigt, leer ohne. Ein gespeicherter geht immer vor, neu gepinnt wird nie still.
    pub fn pinned_for(&self, url: &str) -> String {
        let Some(host) = host_of(url) else { return String::new() };
        self.db_reg.known_hosts.get(&host).or_else(|| self.confirmed_hosts.get(&host)).cloned().unwrap_or_default()
    }

    /// Eine noch angemeldet geparkte Datenbank `i` schließen. Vor dem erneuten Öffnen einer
    /// Server-Datenbank nötig: unter Windows lässt sich die neue Cache-Kopie nicht über eine
    /// offene umbenennen.
    fn release_parked(&mut self, i: usize) {
        if let Some((db, _, _)) = self.parked.remove(&i) {
            db.checkpoint();
        }
    }

    /// Anmeldung an der Datenbank des Anmeldebildschirms mit dessen Eingaben. Fehlt bei einer
    /// gemerkten Server-Datenbank nur der OTP-Code (`LoginState::kek`), mit dem gemerkten Schlüssel.
    fn login_job(&mut self) -> Option<LoginJob> {
        let l = self.login.as_ref()?;
        let e = self.db_reg.list.get(l.index)?;
        let dir = crate::winutil::data_dir();
        let (user, keyfile, password, otp) = (l.user.clone(), l.keyfile.clone(), l.password.clone(), otp_code(&l.otp));
        if !e.is_server() {
            let file = e.file(&dir);
            return Some(Box::new(move || Opening::File(open_file_with_login(&file, &user, &keyfile, &password, &otp))));
        }
        let i = l.index;
        if let Some(kek) = l.kek.clone() {
            return Some(self.server_kek_job(i, kek, otp));
        }
        let url = e.url.clone();
        let input = crate::server::client::OtpInput { code: otp, ticket: self.entry_ticket(i) };
        let pinned = self.pinned_for(&url);
        self.release_parked(i);
        Some(Box::new(move || Opening::Server(open_server_with_login(&url, &pinned, &user, &keyfile, &password, input, &dir))))
    }

    /// Server-Datenbank `i` mit dem gemerkten Kontoschlüssel öffnen, mit dem Ticket der Sitzung
    /// oder aus `remember.json` und dem OTP-Code `otp` (leer = keiner).
    fn server_kek_job(&mut self, i: usize, kek: crate::dbfile::crypto::SecretKey, otp: String) -> LoginJob {
        let (url, user) = self.db_reg.list.get(i).map(|e| (e.url.clone(), e.user.trim().to_string())).unwrap_or_default();
        let ticket = self.entry_ticket(i);
        let pinned = self.pinned_for(&url);
        self.release_parked(i);
        let dir = crate::winutil::data_dir();
        let input = crate::server::client::OtpInput { code: otp, ticket };
        Box::new(move || {
            Opening::Server(match crate::server::client::ServerTarget::parse(&url) {
                Ok(target) => crate::server::remote::RemoteStore::open(target, &pinned, &user, crate::server::client::Secret::Kek(kek), input, &dir),
                Err(e) => crate::server::remote::Opened::Failed(e.into()),
            })
        })
    }

    /// Anmeldung im Hintergrund-Thread starten; das Ergebnis holt `poll_login` ab.
    fn spawn_login(&mut self, job: LoginJob) {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
        self.login_pending = Some(rx);
    }

    /// Anmelden im Hintergrund; das Ergebnis holt `poll_login` ab.
    pub fn login_submit(&mut self) {
        if self.login_pending.is_some() {
            return;
        }
        if let Some(job) = self.login_job() {
            self.spawn_login(job);
        }
    }

    /// Ergebnis der Anmeldung abholen, einmal je Bild.
    pub fn poll_login(&mut self) {
        let Some(rx) = &self.login_pending else { return };
        match rx.try_recv() {
            Ok(r) => {
                self.login_pending = None;
                self.login_finish(r);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => self.ctx.request_repaint_after(std::time::Duration::from_millis(100)),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.login_pending = None;
                self.login_failed(t("Die Anmeldung ist abgebrochen.", "The sign-in was aborted.").into());
            }
        }
    }

    /// Anmelden ohne Thread (Kern von `login_submit`, für Tests).
    #[cfg(test)]
    pub fn login_submit_blocking(&mut self) {
        if let Some(job) = self.login_job() {
            let r = job();
            self.login_finish(r);
        }
    }

    /// Anmeldung gescheitert: Meldung auf dem Anmeldebildschirm. Ein unbekanntes Zertifikat führt
    /// zur Bestätigung des Fingerabdrucks, danach geht es von selbst weiter. Fehlt der OTP-Code,
    /// kommt das OTP-Feld dazu und das Kennwort bleibt stehen (beim gemerkten Schlüssel einer
    /// Server-Datenbank zählt danach nur der Code); ein falscher Code leert nur das OTP-Feld.
    /// Passt der gemerkte Schlüssel einer Server-Datenbank nicht mehr, ist er danach vergessen.
    fn login_failed(&mut self, e: Fault) {
        let Some(l) = self.login.as_mut() else { return };
        let (i, auto) = (l.index, std::mem::take(&mut l.auto));
        if let Kind::UnknownCert(fp) = &e.kind {
            l.error = Some(new_server_text().into());
            // Gemerkt öffnet nach der Bestätigung `open_server_entry` neu; bleibt sie aus, geht es
            // mit Kennwort weiter
            if auto {
                l.kek = None;
            }
            let host = self.db_reg.list.get(i).and_then(|e| host_of(&e.url)).unwrap_or_default();
            let then: Callback = Box::new(move |app: &mut App| {
                if !app.login.as_ref().is_some_and(|l| l.index == i) {
                    return;
                }
                if auto {
                    app.open_server_entry(i);
                } else {
                    app.login_submit();
                }
            });
            self.open_dialog(Box::new(crate::dialogs::server::FingerprintDlg::new(&host, fp, then)));
            return;
        }
        if matches!(e.kind, Kind::NeedOtp | Kind::BadOtp) {
            l.error = Some(if e.kind == Kind::BadOtp {
                t("Der OTP-Code stimmt nicht.", "The OTP code is wrong.")
            } else if l.kek.is_some() {
                t("Bitte den OTP-Code eingeben.", "Please enter the OTP code.")
            } else {
                t("Dieses Konto ist zusätzlich mit OTP geschützt. Bitte den Code aus der Authenticator-App eingeben.", "This account is also protected by OTP. Please enter the code from the authenticator app.")
            }
            .into());
            l.otp.clear();
            l.need_otp = true;
            l.focus_otp = true;
            return;
        }
        // Code schon benutzt oder zu viele falsche Codes: Kennwort und gemerkter Schlüssel stimmen,
        // es fehlt nur ein neuer Code
        if e.kind == Kind::OtpSpent {
            l.error = Some(e.text);
            l.otp.clear();
            l.need_otp = true;
            l.focus_otp = true;
            return;
        }
        // Der gemerkte Schlüssel zählt nur, solange allein der Code fehlt
        let with_kek = l.kek.take().is_some();
        l.password.clear();
        l.otp.clear();
        if (auto || with_kek) && e.kind == Kind::BadLogin {
            let id = self.db_reg.list.get(i).and_then(|e| crate::dbfile::file::peek_db_id(&e.file(&crate::winutil::data_dir())).ok());
            self.forget_entry_key(i, id.as_deref());
            self.save_reg();
            if let Some(l) = self.login.as_mut() {
                l.error = Some(bad_remembered().into());
                l.remember = true;
            }
            return;
        }
        l.error = Some(e.text);
    }

    fn login_finish(&mut self, r: Opening) {
        use crate::server::remote::Opened;
        if self.login.is_none() {
            return;
        }
        // OTP-Ticket des Servers (neu oder mitgegeben), für die nächste Anmeldung
        let mut ticket = None;
        // Am Server angemeldet (nicht nur die Cache-Kopie geöffnet)
        let online = matches!(r, Opening::Server(Opened::Online(..)));
        let opened: Result<(Box<dyn crate::store::Store>, crate::dbfile::crypto::SecretKey, String), Fault> = match r {
            Opening::File(Ok((file, kek))) => {
                let id = file.db_id();
                self.open_local(file).map(|s| (Box::new(s) as Box<dyn crate::store::Store>, kek, id)).map_err(Fault::from)
            }
            Opening::File(Err(e)) | Opening::Server(Opened::Failed(e)) => Err(e),
            Opening::Server(Opened::Online(s, kek) | Opened::Offline(s, kek)) => {
                let id = crate::store::FileOps::db_id(&s);
                ticket = crate::store::RemoteOps::otp_ticket(&s);
                Ok((Box::new(s), kek, id))
            }
        };
        let (store, kek, db_id) = match opened {
            Ok(o) => o,
            Err(e) => return self.login_failed(e.into()),
        };
        let Some(l) = self.login.as_ref() else { return };
        let (i, user, keyfile, remember) = (l.index, l.user.trim().to_string(), l.keyfile.trim().to_string(), l.remember);
        // Anderes Konto als bisher: dessen gemerkter Schlüssel und sein OTP-Ticket gelten für den
        // Eintrag nicht mehr (`forget_entry_key` nimmt beides)
        if self.db_reg.list.get(i).is_some_and(|e| !e.user.trim().eq_ignore_ascii_case(&user)) {
            self.forget_entry_key(i, Some(&db_id));
        }
        if let Some(e) = self.db_reg.list.get_mut(i) {
            e.user = user;
            e.keyfile = keyfile;
        }
        // Gemerkt wird unter dem Konto, wie es in der Liste steht; abgewählt vergisst Schlüssel
        // und Ticket in `remember.json`
        self.set_remembered(i, &db_id, remember.then_some(&kek));
        // Das Ticket gilt für die Sitzung, gemerkt auch über den Neustart
        if ticket.is_some() {
            self.store_ticket(i, &db_id, ticket);
        }
        // Gesperrt beendet: die Anmeldung an genau der gesperrten Datenbank hebt die Sperre auf, an
        // einer anderen öffnet nur diese (vom Sperrbildschirm aus gibt es keine Anmeldung)
        if self.db_reg.locked.as_ref().is_some_and(|l| l.db_id == db_id) {
            self.db_reg.locked = None;
        }
        // Ein eben bestätigter Fingerabdruck gilt erst ab der gelungenen Anmeldung am Server
        // (gespeichert mit der Liste in `replace_db`); ein schon gespeicherter bleibt. Hat nur die
        // Cache-Kopie geöffnet, hat er nichts bewiesen und wird verworfen
        if let Some(host) = self.db_reg.list.get(i).and_then(|e| host_of(&e.url)) {
            if let Some(fp) = self.confirmed_hosts.remove(&host).filter(|_| online) {
                self.db_reg.known_hosts.entry(host).or_insert(fp);
            }
        }
        // Startaktionen beim ersten Mal übernimmt `replace_db`
        self.switch_db_to(i, store, Some(kek), false);
        self.after_login();
        self.note_locked_personal();
    }

    /// Bei der Anmeldung (nicht beim Entsperren oder Umschalten): ist der eigene persönliche
    /// Bereich gesperrt, eine Meldung im Logbuch und in der Statuszeile mit dem Weg zurück.
    pub fn note_locked_personal(&mut self) {
        if let Some(crate::dbfile::personal::PersonalState::Locked { recoverable, .. }) = self.db.file().map(|f| f.personal_state()) {
            self.log("Warning", &crate::dialogs::personal::locked_note(recoverable), "Remoteject.Account.Personal");
        }
    }

    /// Nach jeder Anmeldung (auch mit gemerktem Schlüssel) und nach dem Entsperren: steht ein
    /// Pflichtwechsel des Kennworts aus, kommt erzwungen "Kennwort ändern", sonst die Prüfung der
    /// verlangten Faktoren.
    fn after_login(&mut self) {
        let Some(me) = self.db.file().map(|f| f.me()) else { return };
        // Rolle in der Datei höher als im signierten Protokoll: angemeldet als Leser
        if self.db.file().is_some_and(|f| f.role_downgraded()) {
            self.log("Warning", role_downgraded_text(), "Remoteject.Account.Role");
        }
        // Hinterlegen des eigenen Bereichs nachholen (schreibt nur, wenn es fehlt oder veraltet
        // ist); an einer Server-Datenbank erledigt das `RemoteStore` selbst
        if self.db.remote().is_none() {
            if let Some(Err(err)) = self.db.file().map(|f| f.catch_up_escrow()) {
                self.log("Error", &err, "Remoteject.Escrow");
            }
        }
        self.report_unfinished();
        if me.must_change {
            self.open_dialog(Box::new(crate::dialogs::accounts::ChangePwDlg::new(true)));
        } else {
            self.enforce_factors(None);
        }
    }

    /// Faktoren, die ein Administrator für das angemeldete Konto verlangt und die noch fehlen
    /// (Anzeigenamen).
    pub fn missing_factors(&self) -> Vec<&'static str> {
        let Some(me) = self.db.file().map(|f| f.me()) else { return Vec::new() };
        let mut missing = Vec::new();
        if me.required.keyfile && !me.uses_keyfile {
            missing.push(t("Schlüsseldatei", "key file"));
        }
        if me.required.otp && !me.otp {
            missing.push("OTP");
        }
        missing
    }

    /// Offline (Cache-Kopie, nur lesend) lässt sich am eigenen Konto nichts einrichten.
    pub(crate) fn read_only(&self) -> bool {
        self.db.remote().is_some_and(|r| r.offline())
    }

    /// Das angemeldete Konto ist noch nicht fertig eingerichtet (Pflichtwechsel des Kennworts oder
    /// verlangte Faktoren, die sich jetzt einrichten lassen): bis dahin keine Startaktionen,
    /// Startverbindungen oder Aufgaben der Sprungliste.
    pub fn setup_pending(&self) -> bool {
        self.must_change() || (!self.read_only() && !self.missing_factors().is_empty())
    }

    /// Verlangt ein Administrator für das eigene Konto OTP oder eine Schlüsseldatei und fehlt etwas
    /// davon: erzwungen "Anmeldung absichern", mit `password` vorbelegt (nach dem Pflichtwechsel
    /// das neue Kennwort). Offline nur ein Hinweis in der Statuszeile, nicht im Logbuch (sonst
    /// stünde er nach jeder Anmeldung dort).
    pub fn enforce_factors(&mut self, password: Option<&str>) {
        let missing = self.missing_factors();
        if missing.is_empty() {
            return;
        }
        if !self.read_only() {
            // Schon offen (etwa nach einem kurzen Aussetzer des Servers): kein zweiter
            if self.dialogs.iter().chain(self.new_dialogs.iter()).any(|d| d.enforces_factors()) {
                return;
            }
            let mut d = crate::dialogs::accounts::SecurityDlg::new(self, true);
            d.password = password.unwrap_or_default().to_string();
            self.open_dialog(Box::new(d));
            return;
        }
        let text = tf(
            "Für dieses Konto verlangt der Administrator zusätzlich: {}. Bitte unter Sicherheit > Anmeldung absichern einrichten, sobald der Server erreichbar ist.",
            "The administrator requires for this account: {}. Please set it up under Security > Secure sign-in once the server is reachable.",
            &[&missing.join(", ")],
        );
        self.set_status("Warning", &text);
    }

    /// Konto fertig eingerichtet (Pflichtwechsel, verlangte Faktoren): die dafür ausgesetzten
    /// Startaktionen der ersten Datenbank nachholen.
    pub fn resume_start(&mut self) {
        if !self.start_done && !self.placeholder {
            self.after_unlock();
        }
    }

    /// Neuer Kontoschlüssel des angemeldeten Kontos (eigenes Kennwort oder Schlüsseldatei
    /// geändert): `kek` und, wenn die aktive Datenbank gemerkt ist, der Schlüssel in
    /// `remember.json`.
    pub fn refresh_kek(&mut self, kek: crate::dbfile::crypto::SecretKey) {
        if let Some((id, user)) = self.remembered_active() {
            self.remember_key(&id, &user, Some(&kek));
        }
        self.kek = Some(kek);
    }

    /// Eigenes Kennwort ändern (Dialog "Kennwort ändern", auch der Pflichtwechsel), mit der
    /// Schlüsseldatei aus der Liste. Danach gilt der neue Kontoschlüssel (`refresh_kek`).
    pub fn change_own_password(&mut self, old: &str, new: &str) -> Result<(), String> {
        let remote = self.db.remote().is_some();
        let (ops, login) = self.own_login(old)?;
        let kek = ops.change_own_password(&login, new).map_err(|e| password_change_failed(e, remote, login.keyfile.is_some()))?;
        self.refresh_kek(kek);
        self.log("Info", t("Kennwort geändert.", "Password changed."), "Remoteject.Account.Password");
        // Beim Pflichtwechsel ausgesetzte Startaktionen der ersten Datenbank
        self.resume_start();
        Ok(())
    }

    /// Bestätigung einer Änderung am eigenen Konto: aktuelles Kennwort und, wenn das Konto eine
    /// hat, die Schlüsseldatei aus der Liste.
    fn own_login(&self, password: &str) -> Result<(&dyn crate::store::FileOps, crate::dbfile::file::Login), String> {
        let Some(ops) = self.db.file() else { return Err(t("Keine Datenbank geöffnet.", "No database open.").into()) };
        if password.is_empty() {
            return Err(t("Bitte zur Bestätigung das aktuelle Kennwort eingeben.", "Please enter the current password to confirm.").into());
        }
        let path = self.db_reg.list.get(self.db_reg.active).map(|e| e.keyfile.trim().to_string()).unwrap_or_default();
        let keyfile = match (ops.me().uses_keyfile, path.is_empty()) {
            (false, _) => None,
            (true, true) => return Err(t("Für dieses Konto ist zusätzlich die Schlüsseldatei nötig.", "This account also needs the key file.").into()),
            (true, false) => Some(crate::dbfile::file::keyfile_hash(std::path::Path::new(&path))?),
        };
        Ok((ops, crate::dbfile::file::Login { password: password.to_string(), keyfile, ..Default::default() }))
    }

    /// Eigene Schlüsseldatei einrichten (`Some`) oder entfernen (`None`), bestätigt mit dem
    /// aktuellen Kennwort. Danach gilt der neue Kontoschlüssel (`refresh_kek`), der Pfad steht im
    /// Eintrag der Liste.
    pub fn set_own_keyfile(&mut self, password: &str, path: Option<&std::path::Path>) -> Result<(), String> {
        let hash = path.map(crate::dbfile::file::keyfile_hash).transpose()?;
        let (ops, login) = self.own_login(password)?;
        let with_keyfile = login.keyfile.is_some();
        let res = ops.set_own_keyfile(&login, hash);
        let (kek, code) = match res {
            Ok(r) => r,
            // Mit offenem Bereich: der neue Schlüssel und Code können schon am Server sein
            Err(e) if self.personal.is_some() => {
                let text = own_login_failed(e.clone(), with_keyfile);
                return Err(crate::dialogs::personal::unclear_upload(self, e.with_text(text)));
            }
            Err(e) => return Err(own_login_failed(e, with_keyfile)),
        };
        self.keyfile_changed(kek, path, code);
        Ok(())
    }

    /// "Neu erzeugen…": neue Schlüsseldatei `target` anlegen und einrichten. Erst werden Kennwort
    /// und bisherige Schlüsseldatei geprüft, dann entsteht die neue Datei unter einem
    /// Zwischennamen daneben, und erst nach gelungenem Wechsel bekommt sie ihren Namen. So
    /// überschreibt nichts die bisherige Datei (ohne sie ließe sich das Konto nirgends mehr mit
    /// Kennwort öffnen), und ein Fehler hinterlässt keine Datei.
    pub fn create_own_keyfile(&mut self, password: &str, target: &std::path::Path) -> Result<(), String> {
        let current = self.db_reg.list.get(self.db_reg.active).map(|e| e.keyfile.trim().to_string()).unwrap_or_default();
        if !current.is_empty() && same_file(std::path::Path::new(&current), target) {
            return Err(t(
                "Das ist die bisherige Schlüsseldatei. Die neue bitte unter einem anderen Namen speichern, die bisherige wird noch zur Bestätigung gebraucht.",
                "This is the current key file. Please save the new one under a different name, the current one is still needed to confirm.",
            )
            .into());
        }
        let (ops, login) = self.own_login(password)?;
        if !ops.check_password(&login) {
            return Err(own_login_failed(Kind::BadLogin.into(), login.keyfile.is_some()));
        }
        let name = target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let tmp = target.with_file_name(format!("{name}.{}.neu", uuid::Uuid::new_v4().simple()));
        crate::dbfile::file::create_keyfile(&tmp)?;
        let hash = match crate::dbfile::file::keyfile_hash(&tmp) {
            Ok(h) => h,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.text);
            }
        };
        let (kek, code) = match ops.set_own_keyfile(&login, Some(hash)) {
            Ok(k) => k,
            Err(e) if self.db.remote().is_some() && !e.kind.nothing_sent() => {
                // Die Verbindung zum Server riss dabei ab: er kann den Wechsel schon übernommen haben
                // und verlangt dann diese Datei. Sie bleibt deshalb liegen.
                let msg = tf(
                    "{}\n\nDie neue Schlüsseldatei bleibt unter {} liegen, denn der Server hat den Wechsel womöglich schon übernommen und verlangt sie dann. Bitte aufbewahren; nach dem Wiederverbinden mit ihr anmelden oder die Schlüsseldatei erneut einrichten.",
                    "{}\n\nThe new key file stays at {}, because the server may already have accepted the change and then requires it. Please keep it; after reconnecting sign in with it or set up the key file again.",
                    &[&e, &tmp.display().to_string()],
                );
                // Mit offenem Bereich auch dessen neuer Schlüssel samt Code, den niemand gesehen hat
                if self.personal.is_some() {
                    return Err(crate::dialogs::personal::unclear_upload(self, e.with_text(msg)));
                }
                return Err(msg);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(own_login_failed(e, login.keyfile.is_some()));
            }
        };
        // Umbenennen ersetzt eine vorhandene andere Datei (der Speichern-Dialog hat gefragt).
        // Scheitert es, gilt die Datei unter dem Zwischennamen: der Eintrag zeigt dorthin.
        match std::fs::rename(&tmp, target) {
            Ok(()) => {
                self.keyfile_changed(kek, Some(target), code);
                Ok(())
            }
            Err(err) => {
                self.keyfile_changed(kek, Some(&tmp), code);
                Err(tf(
                    "Die Schlüsseldatei ist eingerichtet, ließ sich aber nicht umbenennen ({}). Sie liegt unter {}.",
                    "The key file is set up but could not be renamed ({}). It is located at {}.",
                    &[&err.to_string(), &tmp.display().to_string()],
                ))
            }
        }
    }

    /// Nach einem Schlüsseldatei-Wechsel: neuer Kontoschlüssel, Pfad in den Eintrag, Logbuch. Hat
    /// der eigene persönliche Bereich dabei einen neuen Schlüssel bekommen, kommt sein neuer
    /// Wiederherstellungscode `code` einmal in den Code-Dialog.
    fn keyfile_changed(&mut self, kek: crate::dbfile::crypto::SecretKey, path: Option<&std::path::Path>, code: Option<String>) {
        self.refresh_kek(kek);
        let active = self.db_reg.active;
        if let Some(e) = self.db_reg.list.get_mut(active) {
            e.keyfile = path.map(|p| p.display().to_string()).unwrap_or_default();
        }
        self.save_reg();
        let text = if path.is_some() { t("Schlüsseldatei eingerichtet.", "Key file set up.") } else { t("Schlüsseldatei entfernt.", "Key file removed.") };
        self.log("Info", text, "Remoteject.Account.Keyfile");
        if let Some(code) = code {
            crate::dialogs::personal::show_keyfile_code(self, code, path.is_none());
        }
    }

    /// Eigenes OTP einrichten (`Some((Geheimnis, bestätigter Code))`) oder abschalten (`None`),
    /// bestätigt mit dem aktuellen Kennwort. An einer Server-Datenbank meldet das Programm danach
    /// mit dem Code neu an und hält das Ticket fest (`store_ticket`); sonst käme nach Ablauf der Sitzung
    /// "OTP-Bestätigung abgelaufen", ohne je bestätigt zu haben. `Ok(Some(Hinweis))`: eingerichtet,
    /// aber ohne Ticket.
    pub fn set_own_otp(&mut self, password: &str, otp: Option<(&str, &str)>) -> Result<Option<String>, String> {
        let (ops, login) = self.own_login(password)?;
        ops.set_own_otp(&login, otp.map(|o| o.0), None).map_err(|e| own_login_failed(e, login.keyfile.is_some()))?;
        let mut note = None;
        let mut ticket = None;
        if let (Some(r), Some((_, code))) = (self.db.remote(), otp) {
            match r.confirm_otp(code) {
                Ok(()) => ticket = r.otp_ticket(),
                Err(err) => {
                    let text = t(
                        "Am Server gab es mit dem Code keine Bestätigung, die nächste Anmeldung fragt nach dem Code:",
                        "The server did not confirm the code, the next sign-in asks for the code:",
                    );
                    self.log("Warning", &format!("{text} {err}"), "Remoteject.Server.Otp");
                    note = Some(text.trim_end_matches(':').to_string());
                }
            }
        }
        if otp.is_none() || ticket.is_some() {
            let (active, id) = (self.db_reg.active, self.db.file().map(|f| f.db_id()).unwrap_or_default());
            self.store_ticket(active, &id, ticket);
        }
        let text = if otp.is_some() { t("OTP eingerichtet.", "OTP set up.") } else { t("OTP entfernt.", "OTP removed.") };
        self.log("Info", text, "Remoteject.Account.Otp");
        Ok(note)
    }

    /// Die aktive Datenbank ist auf diesem PC gemerkt (Anmeldung ohne Kennwort und Schlüsseldatei).
    pub fn is_remembered(&self) -> bool {
        self.remembered_active().is_some()
    }

    /// Sicherheit > "Anmeldung merken" lässt sich schalten: Datenbank offen und angemeldet
    /// (Kontoschlüssel da, nicht gesperrt), kein Pflichtwechsel und kein erzwungenes Absichern.
    pub fn can_toggle_remember(&self) -> bool {
        self.kek.is_some() && self.db_ready() && !self.setup_pending()
    }

    /// Sicherheit > "Anmeldung merken": die aktive Datenbank merken (`true`, mit dem
    /// Kontoschlüssel der Sitzung und ihrem OTP-Ticket) oder vergessen (`false`, Schlüssel und
    /// Ticket aus `remember.json`; für die Sitzung bleibt das Ticket). Die Sperre (`db_reg.locked`)
    /// bleibt, wie sie ist. Im Bildschirmfoto-Modus nichts.
    pub fn set_remember_here(&mut self, on: bool) {
        if self.screenshot.is_some() || !self.can_toggle_remember() {
            return;
        }
        let (Some(id), Some(kek)) = (self.db.file().map(|f| f.db_id()), self.kek.clone()) else { return };
        // Steht die aktive Datenbank als gesperrt in der Liste, gehört ihr Schlüssel bis zum
        // Entsperren nicht nach `remember.json` (`show_lock_screen`)
        if self.db_reg.locked.as_ref().is_some_and(|l| l.db_id == id) {
            return;
        }
        let i = self.db_reg.active;
        if !on {
            // Nur `remember.json`: das Ticket der Sitzung gilt bis zum Beenden weiter
            let session = self.ticket_key(i).and_then(|k| self.session_tickets.get(&k).cloned().map(|t| (k, t)));
            self.forget_entry_key(i, Some(&id));
            if let Some((k, t)) = session {
                self.session_tickets.insert(k, t);
            }
            self.save_reg();
            self.set_status(
                "Info",
                t(
                    "Anmeldung auf diesem PC vergessen. Beim nächsten Start wird nach dem Kennwort gefragt.",
                    "Sign-in forgotten on this PC. The next start asks for the password.",
                ),
            );
            return;
        }
        self.set_remembered(i, &id, Some(&kek));
        self.save_reg();
        if !self.is_remembered() {
            self.set_status("Warning", t("Die Anmeldung ließ sich auf diesem PC nicht merken (remember.json).", "The sign-in could not be remembered on this PC (remember.json)."));
            return;
        }
        // Das Ticket der Sitzung darf erst neben dem Schlüssel nach `remember.json`
        if let Some(ticket) = self.ticket_key(i).and_then(|k| self.session_tickets.get(&k).cloned()) {
            self.store_ticket(i, &id, Some(ticket));
        }
        let mut text = t("Anmeldung auf diesem PC gemerkt.", "Sign-in remembered on this PC.").to_string();
        if self.db.file().is_some_and(|f| f.me().uses_keyfile) {
            text = format!("{text} {}", crate::dialogs::database::keyfile_remember_hint());
        }
        self.set_status("Info", &text);
    }

    /// Das angemeldete Konto muss sein Kennwort noch ändern (Startkennwort): bis dahin keine
    /// Startaktionen, Startverbindungen oder Aufgaben der Sprungliste.
    pub fn must_change(&self) -> bool {
        self.db.file().is_some_and(|f| f.me().must_change)
    }

    /// "Andere Datenbank" auf dem Anmeldebildschirm: zurück zur bisherigen Datenbank. Gibt es
    /// keine (Start oder keine Datenbank geöffnet), wird `other` geöffnet (Datenbankdatei: deren
    /// Anmeldung), ohne Auswahl bleibt keine Datenbank geöffnet.
    pub fn login_cancel(&mut self, other: Option<usize>) -> Result<(), String> {
        if self.login_pending.is_some() {
            return Ok(());
        }
        self.refuse_while_locked()?;
        if !self.placeholder {
            self.login = None;
            // Die bisherige Datenbank ist noch aktiv und angemeldet
            self.locked = false;
            self.lock_input.clear();
            self.lock_error = None;
            return Ok(());
        }
        let Some(i) = other else {
            self.login = None;
            self.locked = false;
            self.lock_input.clear();
            self.lock_error = None;
            self.db_reg.closed = true;
            self.save_reg();
            return Ok(());
        };
        // Startaktionen der ersten echten Datenbank übernimmt `replace_db`
        self.switch_db(i)
    }

    /// Abgleich der offenen Server-Datenbank, jedes Bild (kehrt sofort zurück, gefragt wird im
    /// Hintergrund alle `POLL_SECS` oder bei `force`). Ein neuer Stand lädt die Ansicht neu; ist
    /// er nicht übernehmbar (Rückspiel, Konto gesperrt, Zertifikat), geht die Datenbank zu.
    /// Gesperrt und während einer Anmeldung ruht er.
    pub fn poll_remote(&mut self, force: bool) {
        if self.placeholder || self.locked {
            return;
        }
        let Some((p, url)) = self.db.remote().map(|r| (r.poll(&self.ctx, force), r.url())) else { return };
        self.handle_poll(p, &url);
    }

    /// Ergebnis eines Abgleichs der Server-Datenbank `url` umsetzen (Kern von `poll_remote`).
    fn handle_poll(&mut self, p: crate::store::Poll, url: &str) {
        use crate::store::Poll;
        const TARGET: &str = "Remoteject.Server.Poll";
        match p {
            Poll::Nothing => {}
            Poll::Changed => self.reload_all(),
            Poll::WentOffline => self.log("Warning", &format!("{} ({url})", Fault::from(Kind::ReadOnly)), TARGET),
            Poll::BackOnline => {
                let text = t("Der Server ist wieder erreichbar, die Datenbank ist wieder schreibbar.", "The server is reachable again, the database is writable again.");
                self.log("Info", &format!("{text} ({url})"), TARGET);
                // Ein anderer PC kann inzwischen gespeichert haben
                self.reload_all();
                // Offline ließen sich verlangte Faktoren nicht einrichten, jetzt erzwungen
                self.enforce_factors(None);
            }
            Poll::Gone => {
                let text = crate::server::remote::gone_text(&self.db_name());
                self.log("Warning", &format!("{text} ({url})"), TARGET);
                self.error(t("Datenbank nur lesend", "Database read-only"), &text);
            }
            Poll::Lost(msg) => {
                // Neuanmeldung mit den Schlüsseln vom Öffnen abgelehnt: das Kennwort wurde
                // inzwischen anderswo geändert oder vom Administrator zurückgesetzt
                let msg = if msg.kind == Kind::BadLogin { password_changed_text().to_string() } else { msg.text };
                let name = self.db_name();
                self.log("Error", &msg, TARGET);
                self.close_db();
                let head = tf("Die Datenbank \"{}\" wurde geschlossen.", "The database \"{}\" was closed.", &[&name]);
                self.error(t("Datenbank geschlossen", "Database closed"), &format!("{head}\n\n{msg}"));
            }
        }
    }

    /// Keine Datenbank geöffnet: nur der Platzhalter, keine Anmeldung offen.
    pub fn no_db(&self) -> bool {
        self.placeholder && self.login.is_none()
    }

    /// Datei > Schließen: aktive Datenbank schließen (nach automatischer Sicherung wie beim
    /// Beenden und `checkpoint` abgemeldet statt geparkt), dahinter der leere Platzhalter
    /// `store::Empty`. Sitzungen laufen weiter, Ansichten und Dialoge der Datenbank gehen zu.
    /// Design, Sprache und Layout bleiben, ihr Stand kommt in die Liste (`Registry::ui`).
    pub fn close_db(&mut self) {
        if self.no_db() || self.login.is_some() || self.locked {
            return;
        }
        self.set_cfg("TreeWidth", &self.tree_width_text());
        self.account_hint = None;
        self.settle_saves();
        self.flush_account();
        self.log("Info", &format!("{} -> {}", t("Datenbank geschlossen", "Database closed"), self.db_name()), "Remoteject.Database.Close");
        self.show_account_hint();
        if self.screenshot.is_none() && !self.placeholder {
            crate::backup::auto_backup_store(&*self.db, &self.db_name());
        }
        self.db.checkpoint();
        self.remember_ui();
        self.drop_db_dialogs();
        drop(std::mem::replace(&mut self.db, Box::new(crate::store::Empty)));
        self.kek = None;
        self.placeholder = true;
        // Ohne offene Datenbank gibt es nichts zu sperren, also auch keine angemeldete dahinter
        self.drop_parked();
        self.login_pending = None;
        self.cfg = load_cfg(&*self.db);
        overlay_global(&mut self.cfg, &self.db_reg);
        // Ansicht, Baumbreite und Layout sind schon angewandt, der Platzhalter übernimmt sie nur
        self.copy_saved_ui();
        self.clear_views();
        self.apps.clear();
        self.keyseqs.clear();
        self.restore_mode = false;
        self.locked = false;
        self.switched = false;
        self.lock_input.clear();
        self.lock_error = None;
        self.db_reg.closed = true;
        self.save_reg();
        self.show_unseen();
    }

    /// Datei > Schließen: erst fertig speichern; scheitert das, bleibt die Datenbank offen.
    pub fn close_db_when_saved(&mut self) {
        self.when_saved(false, |app| app.close_db());
    }

    /// Alle geparkten Datenbanken abmelden: nach ihrer Einstellung sichern (wie beim Beenden) und
    /// fallen lassen. Zurück geht es danach nur mit Kennwort oder gemerktem Schlüssel.
    fn drop_parked(&mut self) {
        let mut parked: Vec<_> = std::mem::take(&mut self.parked).into_iter().collect();
        parked.sort_by_key(|(i, _)| *i);
        for (i, (db, _, _)) in parked {
            if self.screenshot.is_none() {
                crate::backup::auto_backup_store(&*db, &crate::backup::parked_name(self, i, &*db));
            }
            db.checkpoint();
        }
    }

    /// Verbindung zur Datei der aktiven Datenbank schließen, damit sie sich ersetzen lässt
    /// (Wiederherstellen). Der Puffer der wandernden Einstellungen geht vorher in die Datei
    /// (`flush_account`). Danach ist `db` der Platzhalter, alles andere bleibt; als Nächstes
    /// muss `reopen_db` oder (scheitert das) `close_db` folgen.
    pub(crate) fn release_db(&mut self) {
        self.flush_account();
        self.db.checkpoint();
        drop(std::mem::replace(&mut self.db, Box::new(crate::store::Empty)));
    }

    /// Nach `release_db` die Datei `file` des aktiven Eintrags mit dem Kontoschlüssel `kek` von
    /// Konto `user` wieder öffnen, ohne Kennwort, und alles neu laden.
    pub(crate) fn reopen_db(&mut self, file: &std::path::Path, user: &str, kek: crate::dbfile::crypto::SecretKey) -> Result<(), String> {
        let f = crate::dbfile::file::DbFile::open_with_kek(file, user, &kek)?;
        let store = self.open_local(f)?;
        self.replace_db(self.db_reg.active, Box::new(store), Some(kek), false);
        Ok(())
    }

    /// Offene Dialoge, Rückfragen und Rückrufe gehören zur bisherigen Datenbank: weg damit, und
    /// `db_switches` zählt weiter, damit laufende `run_dialogs` nichts mehr ausführt.
    fn drop_db_dialogs(&mut self) {
        // Ein unbestätigter Wiederherstellungscode gehört zur bisherigen Datenbank
        crate::dialogs::personal::drop_pending(self);
        self.dialogs.clear();
        self.new_dialogs.clear();
        self.after.clear();
        self.db_switches += 1;
    }

    /// Baumbreite zum Merken. Mit Nachkommastellen: bei vergrößerter Oberfläche liegt sie zwischen zwei Punkten.
    fn tree_width_text(&self) -> String {
        ((self.tree_width * 100.0).round() / 100.0).to_string()
    }

    /// Platz des Hauptfensters und ob es maximiert ist merken, für den nächsten Start.
    fn keep_window_place(&mut self) {
        let Some((place, maximized)) = self.host_hwnd.and_then(frameject::placement::read) else { return };
        for (k, v) in [(PLACE_KEY, place.to_string()), ("MainFormState", if maximized { "Maximized" } else { "Normal" }.to_string())] {
            if self.cfg_str(k) != v {
                self.set_cfg(k, &v);
            }
        }
    }

    /// Oberflächen-Einstellungen (`UI_KEYS`) der aktiven echten Datenbank in die Liste merken
    /// (gespeichert wird beim Aufrufer). Der Platzhalter hat keine eigenen.
    fn remember_ui(&mut self) {
        if self.placeholder {
            return;
        }
        self.cfg.insert("TreeWidth".into(), self.tree_width_text());
        for k in crate::dbreg::UI_KEYS {
            let v = self.cfg_str(k);
            if !v.is_empty() {
                self.db_reg.ui.insert(k.into(), v);
            }
        }
    }

    /// Umstieg: Einstellungen aus `GLOBAL_KEYS`, die `databases.json` noch nicht kennt, einmalig aus
    /// der eben aktiven echten Datenbank übernehmen und speichern.
    fn adopt_global(&mut self) {
        let mut added = false;
        for &k in crate::dbreg::GLOBAL_KEYS {
            let v = self.cfg_str(k);
            if !self.db_reg.ui.contains_key(k) && !v.is_empty() {
                self.db_reg.ui.insert(k.into(), v);
                added = true;
            }
        }
        if added {
            self.save_reg();
        }
    }

    /// Design und Sprache aus `cfg` anwenden (nach `overlay_global`).
    pub(crate) fn apply_global(&mut self) {
        let look = choice(|k| self.cfg_str(k));
        if look != self.look {
            self.look = look;
            self.pal = look.palette();
            look.apply(&self.ctx);
        }
        let size = text_size(&self.cfg_str("TextSize"));
        if size != self.text_size {
            self.text_size = size;
            frameject::window::request_text_size(&self.ctx, size);
        }
        crate::i18n::set(&self.cfg_str("Language"));
    }

    /// Gemerkte Oberflächen-Einstellungen in den Platzhalter (nur Speicher, nicht angewandt).
    fn copy_saved_ui(&mut self) {
        for k in crate::dbreg::UI_KEYS {
            if let Some(v) = self.db_reg.ui.get(k).cloned() {
                self.db.set_setting(k, &v);
                self.cfg.insert(k.into(), v);
            }
        }
    }

    /// Start mit Platzhalter (keine Datenbank oder Anmeldung): gemerkte Baumbreite und
    /// Layout übernehmen und anwenden.
    fn apply_saved_ui(&mut self) {
        self.copy_saved_ui();
        self.tree_width = self.cfg_str("TreeWidth").parse().unwrap_or(self.tree_width);
    }

    /// Auswahl, Baumdaten und Ansichten gehören zur bisherigen Datenbank; Sitzungs-Tabs bleiben.
    fn clear_views(&mut self) {
        self.selected = None;
        self.rename = None;
        self.tree_drag = None;
        self.sections.drag = None;
        self.clipboard_conn = None;
        self.undo_delete.clear();
        self.checked.clear();
        self.reconnect_ids.clear();
        self.restart.clear();
        // Karten zeigen auf Verbindungen der bisherigen Datenbank
        self.info_cards.clear();
        for i in (0..self.tabs.len()).rev() {
            if !matches!(self.tabs[i], Tab::Session { .. }) {
                self.remove_tab(i);
            }
        }
        self.folders.clear();
        self.conns.clear();
        self.creds.clear();
        self.profiles.clear();
    }

    /// Speicher tauschen: Einstellungen, Design, Sprache und alle Daten kommen aus der neuen
    /// Datenbank. Offene Sitzungen laufen weiter, Ansichten der alten Daten gehen zu. Eine
    /// abgelöste Datenbank bleibt angemeldet in `parked`. `relock`: gesperrt zeigen
    /// (Sperrbildschirm prüft das Konto).
    /// `kek`: Kontoschlüssel der neuen Datenbank (`App::kek`), der bisherige wandert mit ihr.
    fn switch_db_to(&mut self, i: usize, db: Box<dyn crate::store::Store>, kek: Option<crate::dbfile::crypto::SecretKey>, relock: bool) {
        self.set_cfg("TreeWidth", &self.tree_width_text());
        // Ein älterer Hinweis ist schon gezeigt worden
        self.account_hint = None;
        self.settle_saves();
        self.flush_account();
        self.db.checkpoint();
        self.replace_db(i, db, kek, relock);
        self.show_unseen();
    }

    /// Wie `switch_db_to`, schreibt aber nichts mehr in die bisherige Datenbank.
    fn replace_db(&mut self, i: usize, db: Box<dyn crate::store::Store>, kek: Option<crate::dbfile::crypto::SecretKey>, relock: bool) {
        self.drop_db_dialogs();
        // Layout der bisherigen Datenbank merken (gilt beim nächsten Start ohne Datenbank)
        self.remember_ui();
        // Erste echte Datenbank nach dem Start ohne (Platzhalter): deren Startaktionen laufen noch
        let first = self.placeholder && !self.start_done;
        // Ein Rest im Puffer gehört zur bisherigen Datenbank (`switch_db_to` und `release_db`
        // schreiben ihn vorher); die neue gleicht beim ersten Laden ab (`sync_account`)
        self.account_pending.clear();
        self.account_due = None;
        self.account_sync_due = true;
        let old = std::mem::replace(&mut self.db, db);
        let old_kek = std::mem::replace(&mut self.kek, kek);
        // Der Platzhalter (`store::Empty`) wird nie geparkt
        if old.file().is_some() {
            self.parked.insert(self.db_reg.active, (old, self.lock_epoch, old_kek));
        }
        self.placeholder = false;
        self.login = None;
        self.login_pending = None;
        // Neue Datenbank aktiv: die Tasten gehen an ihren Baum
        self.tree_focus = true;
        self.db_reg.active = i;
        self.db_reg.touch(i);
        self.cfg = load_cfg(&*self.db);
        // Beim Umschalten nie in die Datei schreiben: ohne Namen darin genügt der aus der Liste
        if !self.cfg_str(crate::dbreg::NAME_KEY).trim().is_empty() {
            self.db_reg.list[i].name = self.cfg_str(crate::dbreg::NAME_KEY);
        }
        // Ansicht steht in databases.json, die Datenbank ändert sie nicht (erst ihr Konto, in
        // `reload_all`); fehlt dort noch etwas, einmalig von dieser Datenbank übernehmen (Umstieg
        // von Werten je Datenbank)
        self.adopt_global();
        overlay_global(&mut self.cfg, &self.db_reg);
        self.apply_global();
        self.save_reg();
        self.tree_width = self.cfg_str("TreeWidth").parse().unwrap_or(self.tree_width);
        // Auswahl und Ansichten gehören zur alten Datenbank
        self.clear_views();
        // Die Anmeldung ist schon erfolgt (mit Kennwort; solange `db_reg.locked` steht, öffnet
        // `open_remembered` nichts)
        let open = !relock;
        if open {
            self.locked = false;
            self.reload_all();
        } else {
            // Gesperrt: Startaktionen erst nach dem Entsperren (`unlock`)
            self.switched = !first;
            self.show_lock_screen();
        }
        self.log("Info", &format!("{} -> {}", t("Datenbank gewechselt", "Database switched"), self.db_name()), "Remoteject.Database.Switch");
        if open && first {
            self.after_unlock();
        }
        self.show_account_hint();
    }

    /// Wird nach dem Entsperren beim Start ausgeführt (Log aufräumen, Verbindungen wiederherstellen...).
    pub fn after_unlock(&mut self) {
        // Erst nach dem Pflichtwechsel des Kennworts und den verlangten Faktoren (`resume_start`
        // holt sie nach)
        if self.setup_pending() {
            return;
        }
        self.start_done = true;
        self.db.prune_log(self.cfg_i64("LogOverrideTime", 5));
        self.log("Info", &tf("Programmstart -> {} Verbindungen", "Program start -> {} connections", &[&self.conns.iter().filter(|c| !c.deleted).count().to_string()]), "Remoteject.Start");
        self.show_account_hint();
        if self.screenshot.is_some() {
            return;
        }
        if self.cfg_bool("ShowOverviewOnStart") {
            self.open_tab(Box::new(crate::tabs::overview::OverviewTab::default()));
        }
        // Verbindungscheck beim Start: Tab nur bei Fehlern zeigen (ShowOnError)
        if self.cfg_bool("ShowRequirementsCheck") && crate::tabs::requirements::has_errors(self) {
            let v = crate::tabs::requirements::RequirementsTab::new(self);
            self.open_tab(Box::new(v));
        }
        let open = self.cfg_str("OpenConnections");
        let ids: Vec<String> = open.split(';').filter(|s| self.conn(s).is_some_and(|c| !c.deleted)).map(String::from).collect();
        if !ids.is_empty() {
            match self.cfg_str("StartOpenConnections").as_str() {
                "Yes" | "Always" => {
                    for id in ids {
                        self.connect(&id, None);
                    }
                }
                "No" | "Never" => {}
                _ => {
                    let n = ids.len();
                    self.ask(
                        t("Verbindungen wiederherstellen", "Restore connections"),
                        &if n == 1 {
                            t("Beim letzten Beenden war eine Verbindung offen. Wieder öffnen?", "One connection was open when the program was last closed. Reopen it?").to_string()
                        } else {
                            tf("Beim letzten Beenden waren {} Verbindungen offen. Wieder öffnen?", "{} connections were open when the program was last closed. Reopen them?", &[&n.to_string()])
                        },
                        Box::new(move |app: &mut App| {
                            for id in ids {
                                app.connect(&id, None);
                            }
                        }),
                    );
                }
            }
        }
    }

    // ---- Einstellungen (AppSettings) ---------------------------------------------
    pub fn cfg_str(&self, key: &str) -> String {
        self.cfg.get(key).cloned().unwrap_or_default()
    }
    pub fn cfg_bool(&self, key: &str) -> bool {
        self.cfg.get(key).map(|v| v.eq_ignore_ascii_case("true")).unwrap_or(false)
    }
    pub fn cfg_i64(&self, key: &str, default: i64) -> i64 {
        self.cfg.get(key).and_then(|v| v.trim().parse().ok()).unwrap_or(default)
    }
    /// Einstellung setzen. Eine wandernde (`AccountPart`) geht bei einer Änderung zusätzlich in
    /// den Puffer, `poll_account_flush` schreibt ihn nach `ACCOUNT_DELAY` Ruhe ins Konto. Ohne
    /// Anmeldung (Platzhalter, gesperrt) nur lokal.
    pub fn set_cfg(&mut self, key: &str, value: &str) {
        let changed = self.cfg.get(key).map(String::as_str) != Some(value);
        self.set_cfg_local(key, value);
        if changed && AccountPart::of(key).is_some() && self.db.file().is_some() && !self.locked {
            self.account_pending.insert(key.to_string(), value.to_string());
            self.account_due = Some(Instant::now() + ACCOUNT_DELAY);
        }
    }

    /// Wie `set_cfg`, aber nur an diesem PC (`databases.json` oder lokale Einstellungen), nie
    /// ins Konto.
    fn set_cfg_local(&mut self, key: &str, value: &str) {
        if self.put_cfg_local(key, value) {
            self.save_reg();
        }
    }

    /// Kern von `set_cfg_local` ohne `save_reg`; `true`, wenn `databases.json` geändert ist und
    /// gespeichert werden muss.
    fn put_cfg_local(&mut self, key: &str, value: &str) -> bool {
        self.cfg.insert(key.to_string(), value.to_string());
        // Menü Ansicht: in databases.json, gilt so vor der Anmeldung und ohne Datenbank; nach der
        // Anmeldung kommt die Ansicht aus dem Konto und wird hierher gespiegelt (`apply_account_cfg`)
        if crate::dbreg::GLOBAL_KEYS.contains(&key) {
            if self.db_reg.ui.get(key).map(String::as_str) != Some(value) {
                self.db_reg.ui.insert(key.to_string(), value.to_string());
                return true;
            }
            return false;
        }
        self.db.set_setting(key, value);
        // Ohne echte Datenbank (Platzhalter): Oberflächen-Einstellungen in die Liste, sonst gingen
        // sie mit dem Platzhalter verloren
        if self.placeholder && crate::dbreg::UI_KEYS.contains(&key) && self.db_reg.ui.get(key).map(String::as_str) != Some(value) {
            self.db_reg.ui.insert(key.to_string(), value.to_string());
            return true;
        }
        false
    }
    pub fn set_cfg_bool(&mut self, key: &str, value: bool) {
        self.set_cfg(key, if value { "True" } else { "False" });
    }

    pub fn dark(&self) -> bool {
        self.pal.dark
    }

    /// Ansicht > Themes: gilt sofort und für das ganze Programm, steht nur in `databases.json`.
    pub fn set_look(&mut self, look: Choice) {
        self.set_cfg("Design", look.mode.setting());
        self.set_cfg("Look", &look.look_setting());
        self.set_cfg_bool("Gloss", look.gloss);
        self.apply_global();
    }

    /// Ansicht > Sprache: wie `set_look`. Leer heißt Sprache von Windows.
    pub fn set_language(&mut self, code: &str) {
        self.set_cfg("Language", code);
        self.apply_global();
    }

    // ---- Daten laden -----------------------------------------------------------
    pub fn reload_all(&mut self) {
        self.folders = self.db.load_folders();
        self.conns = self.db.load_connections();
        self.creds = self.db.load_credentials();
        self.profiles = self.db.load_settings();
        self.apps = self.db.load_apps();
        self.keyseqs = self.db.load_keyseqs();
        self.protected = match self.db.file() {
            Some(f) => self.folders.iter().filter(|x| f.scope_of(&x.id).is_some_and(|s| same_id(&s, &x.id))).map(|x| x.id.to_lowercase()).collect(),
            None => Default::default(),
        };
        self.personal = self.db.file().and_then(|f| f.personal_area());
        self.reload_policy();
        self.reload_prefs();
        if !self.locked && std::mem::take(&mut self.account_sync_due) {
            self.sync_account();
        }
        self.apply_account_cfg();
        self.fav_collapsed = self.db.local_flag(FAV_COLLAPSED);
        self.refresh_superadmin();
        self.reload_icons();
        if self.jump_stale() {
            crate::jumplist::update(self);
        }
    }

    pub fn reload_policy(&mut self) {
        let s = self.db.file().map(|f| f.db_settings()).unwrap_or_default();
        self.policy = crate::dialogs::dbsettings::Policy::of(&s);
        self.remotehelp_ou = s.get(crate::dbreg::REMOTE_HELP_KEY).cloned().unwrap_or_default();
        self.remotehelp_secs = crate::remotehelp::every(s.get(crate::dbreg::REMOTE_HELP_SECS_KEY));
    }

    /// Liest die eigene Zeile `user_prefs` einmal und füllt `prefs` und `favorites`.
    fn reload_prefs(&mut self) {
        self.prefs = self.db.file().map(|f| f.own_prefs()).unwrap_or_default();
        self.favorites = self.prefs.favorites.iter().map(|f| f.to_ascii_lowercase()).collect();
    }

    /// Überlagert `cfg` mit den Werten aus dem Konto (`AccountPart`) und spiegelt geänderte lokal
    /// (`set_cfg_local`, die Ansicht nach `databases.json`). Ausgelassen: Schlüssel im Puffer und
    /// vorgemerkte (`ACCOUNT_PENDING`), sonst nähme ein Neuladen eine Änderung dieses PCs zurück,
    /// die noch nicht im Konto steht; eine vorgemerkte Ansicht gilt mit ihrem Wert aus der `.db3`
    /// dieser Datenbank. Gesperrt bleibt die Ansicht aus `databases.json`.
    fn apply_account_cfg(&mut self) {
        let pending = self.account_pending_keys();
        let mut changed = Vec::new();
        for &part in AccountPart::ALL {
            if part == AccountPart::View && self.locked {
                continue;
            }
            let vals = part.get(&self.prefs);
            for &k in part.keys() {
                if self.account_pending.contains_key(k) {
                    continue;
                }
                let v = if pending.iter().any(|p| p == k) {
                    if part != AccountPart::View {
                        continue;
                    }
                    self.db.get_setting(k)
                } else {
                    // Kennt die Ansicht des Kontos den Schlüssel noch nicht (älter als er), gilt der
                    // Standard und nicht, was ein anderes Konto auf diesem PC eingestellt hat
                    let default = || (part == AccountPart::View).then(|| crate::defaults::APP_DEFAULTS.iter().find(|(d, _)| *d == k).map(|(_, v)| v.to_string())).flatten();
                    vals.and_then(|m| m.get(k).cloned().or_else(default))
                };
                if let Some(v) = v.filter(|v| self.cfg.get(k) != Some(v)) {
                    changed.push((k, v));
                }
            }
        }
        let view = changed.iter().any(|(k, _)| AccountPart::of(k) == Some(AccountPart::View));
        // `databases.json` einmal am Ende, nicht je Schlüssel
        let mut reg = false;
        for (k, v) in changed {
            reg |= self.put_cfg_local(k, &v);
        }
        if reg {
            self.save_reg();
        }
        if view {
            self.apply_global();
        }
    }

    /// Vorgemerkte Schlüssel (`ACCOUNT_PENDING`, lokal je Datenbank, nie im Konto)
    fn account_pending_keys(&self) -> Vec<String> {
        self.db.get_setting(ACCOUNT_PENDING).unwrap_or_default().split(',').map(str::trim).filter(|k| !k.is_empty()).map(String::from).collect()
    }

    fn set_account_pending_keys(&mut self, keys: &[String]) {
        let v = keys.join(",");
        if self.db.get_setting(ACCOUNT_PENDING).unwrap_or_default() != v {
            self.db.set_setting(ACCOUNT_PENDING, &v);
        }
    }

    /// Vorgemerkte Schlüssel mit ihren lokalen Werten, dazu `extra` (gewinnt). Eine vorgemerkte
    /// Ansicht nimmt den Wert aus der `.db3` dieser Datenbank (`databases.json` gilt für alle).
    fn account_values(&self, extra: &std::collections::BTreeMap<String, String>) -> std::collections::BTreeMap<String, String> {
        let local = |k: &str| match AccountPart::of(k) {
            Some(AccountPart::View) => self.db.get_setting(k).or_else(|| self.cfg.get(k).cloned()),
            Some(AccountPart::Options) => self.cfg.get(k).cloned(),
            None => None,
        };
        let mut vals: std::collections::BTreeMap<String, String> = self.account_pending_keys().into_iter().filter_map(|k| local(&k).map(|v| (k, v))).collect();
        vals.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
        vals
    }

    /// Ein `update_prefs`: `vals` ins Konto, jeder Schlüssel in seinen Teil. Fehlt ein Teil ganz
    /// (`None`), übernimmt er vorher alle seine Schlüssel mit den Werten dieses PCs (Umstieg).
    /// Ein roher Teil (neuere Fassung) bleibt unberührt; trifft `vals` ihn, lehnt `update_prefs`
    /// das Ganze ab (`newer_version`). Entschieden wird in der Closure, also unter der
    /// Schreibsperre mit frisch gelesener Zeile.
    fn write_account(&self, vals: &std::collections::BTreeMap<String, String>) -> Result<(), Fault> {
        if let Some(why) = self.favorite_refusal() {
            return Err(why.into());
        }
        let Some(f) = self.db.file() else { return Ok(()) };
        let cfg = &self.cfg;
        f.update_prefs(&mut |p| {
            let mut changed = false;
            for &part in AccountPart::ALL {
                let mine: Vec<_> = vals.iter().filter(|(k, _)| part.keys().contains(&k.as_str())).collect();
                if p.kept_raw(part.field()) && mine.is_empty() {
                    continue;
                }
                let map = part.get_mut(p).get_or_insert_with(|| {
                    changed = true;
                    part.keys().iter().filter_map(|&k| cfg.get(k).map(|v| (k.to_string(), v.clone()))).collect()
                });
                for (k, v) in mine {
                    if map.get(k) != Some(v) {
                        map.insert(k.clone(), v.clone());
                        changed = true;
                    }
                }
            }
            changed
        })
    }

    /// Beim Öffnen (erstes `reload_all` entsperrt): vorgemerkte Werte nachschreiben und, wo ein
    /// Teil im Konto fehlt, den Umstieg, beides in einem `update_prefs`. Abgelehnt (nur lesend,
    /// Pflichtwechsel) oder gescheitert bleibt alles lokal, der nächste Versuch beim nächsten Öffnen.
    fn sync_account(&mut self) {
        if self.db.file().is_none() || self.favorite_refusal().is_some() {
            return;
        }
        let vals = self.account_values(&Default::default());
        if vals.is_empty() && AccountPart::ALL.iter().all(|p| p.present(&self.prefs)) {
            return;
        }
        if self.db.remote().is_some() {
            return self.save_account();
        }
        match self.write_account(&vals) {
            Ok(()) => {
                self.set_account_pending_keys(&[]);
                self.reload_prefs();
            }
            Err(e) if !vals.is_empty() => self.account_warn(&e),
            Err(_) => {}
        }
    }

    /// Puffer der wandernden Einstellungen in einem `update_prefs` ins Konto, vorgemerkte Werte
    /// gleich mit. Scheitert es, gilt die Änderung nur lokal: die Schlüssel werden vorgemerkt
    /// (`ACCOUNT_PENDING`) und die Statuszeile sagt es. Aus dem Tick (`poll_account_flush`), dem
    /// Optionen- und Toolbar-Dialog, vor dem Datenbankwechsel und Umzug, beim Schließen und Beenden.
    /// Wartet auf den Server; ohne Klick geht es über `flush_account_soon`.
    pub fn flush_account(&mut self) {
        self.account_due = None;
        let buf = std::mem::take(&mut self.account_pending);
        if buf.is_empty() || self.db.file().is_none() {
            return;
        }
        self.account_hint = None;
        let vals = self.account_values(&buf);
        let refused = self.favorite_refusal().is_some();
        match self.write_account(&vals) {
            Ok(()) => {
                self.set_account_pending_keys(&[]);
                self.reload_prefs();
                // Unter der Sperre frisch gelesen: Werte eines anderen PCs gelten gleich
                self.apply_account_cfg();
            }
            Err(e) => {
                self.keep_for_later(buf);
                // Wie `write_prefs`: ein Server-Speicher kann bei einem Konflikt einen neuen Stand
                // gezogen haben (die vorgemerkten Schlüssel lässt die Überlagerung aus)
                if !refused {
                    self.reload_all();
                }
                self.account_warn(&e);
            }
        }
    }

    /// Werte vormerken (`ACCOUNT_PENDING`), das nächste Öffnen schreibt sie ins Konto.
    fn keep_for_later(&mut self, buf: std::collections::BTreeMap<String, String>) {
        // Die Ansicht steht sonst nur in `databases.json`: vorgemerkt gilt der Wert dieser
        // Datenbank, auch nach einem Wechsel
        for (k, v) in buf.iter().filter(|(k, _)| AccountPart::of(k) == Some(AccountPart::View)) {
            self.db.set_setting(k, v);
        }
        let mut keys = self.account_pending_keys();
        let new: Vec<String> = buf.into_keys().filter(|k| !keys.contains(k)).collect();
        keys.extend(new);
        self.set_account_pending_keys(&keys);
    }

    /// Wie `flush_account`, am Server im Hintergrund: der Puffer bleibt bis zur Bestätigung stehen, so
    /// überlebt er einen Fehler, und ein inzwischen neuer Wert gewinnt.
    pub fn flush_account_soon(&mut self) {
        self.account_due = None;
        if !self.account_pending.is_empty() {
            self.save_account();
        }
    }

    /// Puffer und Vorgemerktes ins Konto. Abgelehnt (nur lesend, Pflichtwechsel) wie `flush_account`.
    fn save_account(&mut self) {
        if self.db.remote().is_none() || self.favorite_refusal().is_some() || self.in_group {
            return self.flush_account();
        }
        self.account_hint = None;
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Default::default()));
        let put = sent.clone();
        self.save_quietly(
            move |app| {
                let vals = app.account_values(&app.account_pending);
                app.write_account(&vals)?;
                *put.borrow_mut() = vals;
                Ok(())
            },
            move |app, r| match r {
                Ok(()) => {
                    let sent: std::collections::BTreeMap<String, String> = sent.take();
                    app.account_pending.retain(|k, v| sent.get(k) != Some(v));
                    // Ein neuerer Wert, der inzwischen selbst scheiterte, bleibt vorgemerkt
                    let left = app.account_values(&Default::default());
                    let keys: Vec<String> = app.account_pending_keys().into_iter().filter(|k| left.get(k).is_some_and(|v| sent.get(k) != Some(v))).collect();
                    app.set_account_pending_keys(&keys);
                    app.reload_prefs();
                    app.apply_account_cfg();
                }
                Err(e) => {
                    let buf = std::mem::take(&mut app.account_pending);
                    app.account_due = None;
                    if buf.is_empty() && app.account_pending_keys().is_empty() {
                        return;
                    }
                    app.keep_for_later(buf);
                    app.account_warn(&e);
                }
            },
        );
    }

    /// Wandernde Einstellung kam nicht ins Konto: Hinweis ins Logbuch und in die Statuszeile.
    /// Wechsel, Anlegen, Schließen und Start schreiben danach selbst eine Zeile hinein, sie zeigen
    /// ihn danach noch einmal (`show_account_hint`). Er gilt bis zum nächsten `flush_account`.
    fn account_warn(&mut self, err: &str) {
        let text = account_local_text(err);
        self.log("Warning", &text, "Remoteject.Account.Settings");
        self.account_hint = Some(text);
    }

    /// Hinweis aus `account_warn` wieder in die Statuszeile, nach der eigenen Logzeile des Aufrufers.
    fn show_account_hint(&mut self) {
        if let Some(h) = self.account_hint.clone() {
            self.set_status("Warning", &h);
        }
    }

    /// Einmal je Bild: schreibt den Puffer, sobald `account_due` erreicht ist.
    pub fn poll_account_flush(&mut self) {
        self.poll_account_flush_at(Instant::now());
    }

    /// Kern von `poll_account_flush` mit vorgegebener Zeit (Tests).
    pub fn poll_account_flush_at(&mut self, now: Instant) {
        let Some(due) = self.account_due else { return };
        if now >= due {
            self.flush_account_soon();
        } else {
            self.ctx.request_repaint_after(due - now);
        }
    }

    /// Persönlichen RDP-Standard speichern; Fehler (auch die Ablehnung) gehen an den Aufrufer.
    pub fn set_rdp_default(&mut self, d: crate::rdp_personal::RdpDefault) -> Result<(), Fault> {
        self.write_prefs(&mut |p| {
            if p.rdp_default == d {
                return false;
            }
            p.rdp_default = d.clone();
            true
        })
    }

    /// Eigenen Zugang zum RustDesk-Server setzen, ohne Adresse und Token entfernen.
    pub fn set_rustdesk(&mut self, a: crate::rustdesk::Account) -> Result<(), Fault> {
        let a = (!a.url.is_empty() || !a.token.is_empty()).then_some(a);
        self.write_prefs(&mut |p| {
            let changed = p.rustdesk != a;
            p.rustdesk = a.clone();
            changed
        })
    }

    /// Eigenes AD-Konto für die Remotehilfe setzen, leer entfernen.
    pub fn set_remotehelp(&mut self, a: crate::remotehelp::Account) -> Result<(), Fault> {
        let a = (a != Default::default()).then_some(a);
        self.write_prefs(&mut |p| {
            let changed = p.remotehelp != a;
            p.remotehelp = a.clone();
            changed
        })
    }

    /// Ausnahme für eine Verbindung setzen; `None` oder eine leere Ausnahme entfernt den Eintrag.
    pub fn set_rdp_exception(&mut self, conn_id: &str, ex: Option<crate::rdp_personal::RdpException>) -> Result<(), Fault> {
        let ex = ex.filter(|e| !e.is_empty());
        self.write_prefs(&mut |p| {
            // Schlüssel ohne Groß/Klein finden, damit kein zweiter Eintrag entsteht
            let key = p.rdp_exceptions.keys().find(|k| k.eq_ignore_ascii_case(conn_id)).cloned().unwrap_or_else(|| conn_id.to_string());
            match &ex {
                Some(e) => {
                    if p.rdp_exceptions.get(&key) == Some(e) {
                        return false;
                    }
                    p.rdp_exceptions.insert(key, e.clone());
                    true
                }
                None => p.rdp_exceptions.remove(&key).is_some(),
            }
        })
    }

    fn write_prefs(&mut self, change: &mut dyn FnMut(&mut crate::dbfile::prefs::Prefs) -> bool) -> Result<(), Fault> {
        if let Some(why) = self.favorite_refusal() {
            return Err(why.into());
        }
        let Some(r) = self.db.file().map(|f| f.update_prefs(change)) else { return Ok(()) };
        match r {
            Ok(()) => self.reload_prefs(),
            // Wie `store_err` (ohne Meldung, die zeigt der Aufrufer): ein Server-Speicher zieht bei
            // einem Konflikt den neuen Stand in den Cache, ohne dass ein Abgleich ihn meldet
            Err(_) => self.reload_all(),
        }
        r
    }

    /// Hinweis zu einer RDP-Verbindung: welche Blöcke der Anzeige für das Konto persönlich gelten
    /// und woher (eigener Standard oder Ausnahme). `None`, wenn nichts Persönliches greift.
    pub fn personal_rdp_note(&self, c: &Connection) -> Option<String> {
        use crate::rdp_personal::{exception_for, ExBlock};
        if c.protocol != Protocol::Rdp {
            return None;
        }
        let remoteapp = matches!(self.effective_settings(c), ProtoSettings::Rdp(s) if s.remoteapp);
        let ex = exception_for(&self.prefs.rdp_exceptions, &c.id);
        let d = &self.prefs.rdp_default;
        // Quelle je Block: Ausnahme (Connection = nichts Persönliches), sonst Standard
        fn src<T>(ex: Option<&ExBlock<T>>, def: bool) -> Option<bool> {
            match ex {
                Some(ExBlock::Connection) => None,
                Some(ExBlock::Own(_)) => Some(true),
                None => def.then_some(false),
            }
        }
        let parts = [
            (t("Fenster und Auflösung", "Window and resolution"), if remoteapp { None } else { src(ex.and_then(|e| e.window.as_ref()), d.window.is_some()) }),
            (t("Darstellung", "Appearance"), src(ex.and_then(|e| e.look.as_ref()), d.look.is_some())),
            (t("Sound und Tastatur", "Sound and keyboard"), src(ex.and_then(|e| e.sound.as_ref()), d.sound.is_some())),
        ];
        let list: Vec<String> = parts
            .into_iter()
            .filter_map(|(name, from)| {
                from.map(|own| format!("{name}: {}", if own { t("deine Ausnahme", "your exception") } else { t("dein Standard", "your default") }))
            })
            .collect();
        if list.is_empty() {
            return None;
        }
        Some(format!("{} ({})", t("Für dich gilt eine persönliche Anzeige", "A personal display applies to you"), list.join("; ")))
    }

    /// Steht die Verbindung in den eigenen Favoriten (ohne Groß/Klein)?
    pub fn is_favorite(&self, conn_id: &str) -> bool {
        !self.favorites.is_empty() && self.favorites.contains(&conn_id.to_ascii_lowercase())
    }

    /// Verbindung zu den eigenen Favoriten hinzufügen oder entfernen; Fehler wie beim Speichern.
    pub fn set_favorite(&mut self, conn_id: &str, on: bool) {
        if self.db.file().is_none() {
            return;
        }
        let (id, what) = (conn_id.to_string(), self.conn(conn_id).map(|c| c.name.clone()).unwrap_or_default());
        self.save_later(
            &what,
            move |app| {
                app.db.file().map_or(Ok(()), |f| f.set_favorite(&id, on))?;
                app.reload_prefs();
                Ok(())
            },
            |app, r| {
                app.saved_ok(r);
            },
        );
    }

    /// Warum sich die eigenen Favoriten gerade nicht ändern lassen, `None`: es geht. Jede Rolle
    /// darf, nur nicht nur lesend (Server weg) und nicht vor dem Pflichtwechsel des Kennworts.
    pub fn favorite_refusal(&self) -> Option<String> {
        if self.read_only() {
            return Some(read_only_text().into());
        }
        self.must_change().then(crate::dbfile::prefs::need_password_change)
    }

    /// Favoriten für den Abschnitt im Baum: Verbindungen, die das Konto im Baum sieht (nicht im
    /// Papierkorb, kein Ordner darüber im Papierkorb, Ordnerkette bis zur Wurzel lesbar) und die
    /// zur Suche passen; nach Name ohne Groß/Klein.
    pub fn visible_favorites(&self) -> Vec<&Connection> {
        let mut v = self.favorite_conns();
        v.retain(|c| crate::mainui::matches_search(self, c));
        v
    }

    /// Dieselben ohne die Suche des Baums (Übersicht).
    pub fn favorite_conns(&self) -> Vec<&Connection> {
        let mut v: Vec<&Connection> = self
            .conns
            .iter()
            .filter(|c| !c.deleted && self.is_favorite(&c.id))
            .filter(|c| {
                let chain = self.ancestors(&c.parent);
                chain.last().is_some_and(|f| same_id(&f.id, ROOT_FOLDER)) && !chain.iter().any(|f| f.deleted)
            })
            .collect();
        v.sort_by_cached_key(|c| (c.name.to_lowercase(), c.id.to_lowercase()));
        v
    }

    /// Stand für Sicherheit > Superadmin neu lesen: nach `reload_all` und nach Änderungen am
    /// Notfallschlüssel oder am Superadmin.
    pub fn refresh_superadmin(&mut self) {
        let ops = self.db.file();
        self.superadmin = ops.and_then(|o| o.superadmin_info());
        self.escrow_set = ops.is_some_and(|o| o.escrow_info().is_some());
    }

    /// Zeigt die Sprungliste andere Einträge als jetzt gewünscht (etwa Namen von Verbindungen, die
    /// das Konto nach einem Entzug nicht mehr sieht)? Vor ihrem ersten Aufbau nie.
    pub fn jump_stale(&self) -> bool {
        self.jump_shown.as_ref().is_some_and(|shown| *shown != crate::jumplist::wanted(self))
    }

    /// Ist der Ordner selbst geschützt (Schloss im Baum)?
    pub fn is_protected(&self, folder_id: &str) -> bool {
        self.protected.contains(&folder_id.to_lowercase())
    }

    pub fn reload_icons(&mut self) {
        self.icons = self.db.load_icons();
        self.icon_tex.clear();
        for i in &self.icons {
            if i.system || i.png.len() < 8 {
                continue;
            }
            if let Ok(img) = image::load_from_memory(&i.png) {
                let rgba = img.to_rgba8();
                let ci = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
                let tex = self.ctx.load_texture(format!("icon-{}", i.id), ci, egui::TextureOptions::LINEAR);
                self.icon_tex.insert(i.id.clone(), tex);
            }
        }
    }

    // ---- Suchen ----------------------------------------------------------------
    pub fn folder(&self, id: &str) -> Option<&Folder> {
        self.folders.iter().find(|f| same_id(&f.id, id))
    }
    pub fn folder_mut(&mut self, id: &str) -> Option<&mut Folder> {
        self.folders.iter_mut().find(|f| same_id(&f.id, id))
    }
    pub fn conn(&self, id: &str) -> Option<&Connection> {
        self.conns.iter().find(|c| same_id(&c.id, id))
    }
    pub fn conn_mut(&mut self, id: &str) -> Option<&mut Connection> {
        self.conns.iter_mut().find(|c| same_id(&c.id, id))
    }
    pub fn cred(&self, id: &str) -> Option<&Credential> {
        self.creds.iter().find(|c| same_id(&c.id, id))
    }
    pub fn profile(&self, id: &str) -> Option<&SettingProfile> {
        self.profiles.iter().find(|c| same_id(&c.id, id))
    }
    pub fn app_by_id(&self, id: i64) -> Option<&ExtApp> {
        self.apps.iter().find(|a| a.id == id)
    }

    /// Kinder eines Ordners (ohne gelöschte), sortiert nach Sortiermodus.
    pub fn children(&self, folder_id: &str) -> (Vec<&Folder>, Vec<&Connection>) {
        let all = self.restore_mode;
        let mut fs: Vec<&Folder> = self.folders.iter().filter(|f| (all || !f.deleted) && same_id(&f.parent, folder_id) && !same_id(&f.id, ROOT_FOLDER)).collect();
        let mut cs: Vec<&Connection> = self.conns.iter().filter(|c| (all || !c.deleted) && same_id(&c.parent, folder_id)).collect();
        let mode = self.cfg_str("TreeSortingMode");
        if mode == "NoSorting" {
            // Reihenfolge wie gespeichert
        } else if mode == "ManualSorting" {
            fs.sort_by(|a, b| a.sorting.cmp(&b.sorting).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
            cs.sort_by(|a, b| a.sorting.cmp(&b.sorting).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        } else {
            fs.sort_by(|a, b| natural_cmp(&a.name, &b.name));
            cs.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        }
        (fs, cs)
    }

    /// Ordnerkette von der Verbindung/dem Ordner bis zur Wurzel (nächster zuerst).
    pub fn ancestors(&self, parent: &str) -> Vec<&Folder> {
        let mut out = Vec::new();
        let mut cur = parent.to_string();
        for _ in 0..64 {
            let Some(f) = self.folder(&cur) else { break };
            out.push(f);
            if same_id(&f.id, ROOT_FOLDER) {
                break;
            }
            cur = f.parent.clone();
        }
        out
    }

    pub fn is_descendant(&self, folder: &str, maybe_ancestor: &str) -> bool {
        self.ancestors(folder).iter().any(|f| same_id(&f.id, maybe_ancestor))
    }

    /// Ordner, von denen eine Stelle erbt (nächster zuerst): wie `ancestors`, im persönlichen
    /// Bereich aber nur bis zum Bereich selbst. Aus dem Team (auch der Wurzel) erbt er nichts.
    /// Ebenso endet sie am ersten übernommenen Bereich (`taken_over`), der selbst zählt noch.
    pub fn inherit_chain(&self, parent: &str) -> Vec<&Folder> {
        let mut v = self.ancestors(parent);
        if let Some(p) = self.personal.as_deref() {
            if let Some(i) = v.iter().position(|f| same_id(&f.id, p)) {
                v.truncate(i + 1);
            }
        }
        if let Some(i) = v.iter().position(|f| f.taken_over) {
            v.truncate(i + 1);
        }
        v
    }

    // ---- Vererbung -------------------------------------------------------------
    /// Woher die Verbindung ihre Einstellungen hat. Eine Zuordnung außerhalb ihres Bereichs wirkt
    /// nicht (`effective_settings`) und zählt deshalb als "Erben".
    pub fn settings_source(&self, c: &Connection) -> Source {
        match c.setting.as_deref().and_then(|id| self.profile(id)) {
            None => Source::Inherit,
            Some(p) if !self.in_scope(&p.scope, &c.parent) => Source::Inherit,
            Some(p) if p.is_group => Source::Group,
            Some(_) => Source::Own,
        }
    }

    /// Wie `settings_source` für die Anmeldedaten.
    pub fn cred_source(&self, c: &Connection) -> Source {
        match c.credential.as_deref().and_then(|id| self.cred(id)) {
            None => Source::Inherit,
            Some(p) if !self.in_scope(&p.scope, &c.parent) => Source::Inherit,
            Some(p) if p.is_group => Source::Group,
            Some(_) => Source::Own,
        }
    }

    /// Liegt der Bereich `scope` an der Stelle `folder_id`, ist er also der Ordner selbst oder ein
    /// Vorfahr? Nur dort darf ein Eintrag zugeordnet sein (Entwurf 6.7); die Wurzel passt überall
    /// außer im persönlichen Bereich, dort passen nur dessen Einträge (`inherit_chain`). Einträge
    /// des Bereichs passen im Team nie, er ist kein Vorfahr eines Team-Ordners. Ein übernommener
    /// Bereich (`taken_over`) gilt wie der persönliche: Zuordnungen auf Team-Einträge, die die
    /// ausgeschiedene Person dort gesetzt haben kann, wirken auch nach der Übernahme nicht.
    pub fn in_scope(&self, scope: &str, folder_id: &str) -> bool {
        let root = scope.is_empty() || same_id(scope, ROOT_FOLDER);
        if self.in_personal(folder_id) || self.taken_over_root(folder_id).is_some() {
            !root && self.inherit_chain(folder_id).iter().any(|f| same_id(&f.id, scope))
        } else {
            root || self.ancestors(folder_id).iter().any(|f| same_id(&f.id, scope))
        }
    }

    /// Anzeigename eines Bereichs: "Wurzel" oder der Pfad des Ordners ab der obersten Ebene.
    pub fn scope_name(&self, scope: &str) -> String {
        if scope.is_empty() || same_id(scope, ROOT_FOLDER) {
            return t("Wurzel", "Root").into();
        }
        let path: Vec<&str> = self.ancestors(scope).iter().rev().filter(|f| !same_id(&f.id, ROOT_FOLDER)).map(|f| f.name.as_str()).collect();
        if path.is_empty() {
            t("unbekannter Ordner", "unknown folder").into()
        } else {
            path.join("\\")
        }
    }

    /// Wo ein Ordner im Baum steht, von oben bis zu ihm selbst: "Verbindungen", "Rechenzentrum".
    /// Der persönliche Bereich ist im Baum ein eigener Abschnitt und beginnt mit sich selbst.
    pub fn place_path(&self, folder_id: &str) -> Vec<String> {
        let personal = self.in_personal(folder_id);
        self.ancestors(folder_id).iter().rev().filter(|f| !(personal && same_id(&f.id, ROOT_FOLDER))).map(|f| f.title().to_string()).collect()
    }

    /// Name eines Gruppeneintrags samt Bereich, in der Wurzel ohne: "RZ-Admin (Rechenzentrum)".
    /// Namen sind nur je Bereich eindeutig, erst der Bereich unterscheidet sie in Auswahllisten.
    pub fn scoped_label(&self, name: &str, scope: &str) -> String {
        if scope.is_empty() || same_id(scope, ROOT_FOLDER) {
            name.to_string()
        } else {
            format!("{name} ({})", self.scope_name(scope))
        }
    }

    /// Bereiche, die das Konto für neue Gruppenanmeldedaten und Gruppeneinstellungen an der
    /// Stelle `at` wählen darf (ID, Anzeige): im Team die Wurzel und jeder geschützte Ordner, in
    /// dem es ändern darf; im persönlichen Bereich nur dessen geschützte Ordner (der Bereich),
    /// ebenso im übernommenen Bereich (`in_scope`).
    pub fn scope_choices(&self, at: &str) -> Vec<(String, String)> {
        let personal = self.in_personal(at);
        let taken = |id: &str| self.taken_over_root(id).map(|f| f.id.to_lowercase());
        let walled = taken(at);
        let mut out = Vec::new();
        if !personal && walled.is_none() && self.can_edit_in(ROOT_FOLDER) {
            out.push((root_scope(), t("Wurzel (für alle lesbar)", "Root (readable by everyone)").to_string()));
        }
        let mut prot: Vec<(String, String)> = self
            .folders
            .iter()
            .filter(|f| {
                !f.deleted && self.is_protected(&f.id) && self.in_personal(&f.id) == personal && taken(&f.id) == walled && self.can_edit_in(&f.id)
            })
            .map(|f| (f.id.clone(), self.scope_name(&f.id)))
            .collect();
        prot.sort_by(|a, b| natural_cmp(&a.1, &b.1));
        out.extend(prot);
        out
    }

    /// Bereich, mit dem ein neuer Gruppeneintrag beginnt: der des Ordners `folder_id` (nächster
    /// geschützter Ordner ab ihm aufwärts), wenn das Konto dort ändern darf, sonst die Wurzel; im
    /// persönlichen Bereich immer der Bereich, im übernommenen statt der Wurzel der übernommene
    /// Ordner (die Wurzel gilt dort nicht, `in_scope`).
    pub fn default_scope(&self, folder_id: &str) -> String {
        if self.in_personal(folder_id) {
            if let Some(p) = &self.personal {
                return p.clone();
            }
        }
        match self.db.file().and_then(|f| f.scope_of(folder_id)) {
            Some(s) if self.can_edit_in(&s) => self.folder(&s).map(|f| f.id.clone()).unwrap_or(s),
            _ => self.taken_over_root(folder_id).map(|f| f.id.clone()).unwrap_or_else(root_scope),
        }
    }

    /// Gruppenanmeldedaten (eine Verbindungsart oder alle), die an der Stelle `folder_id`
    /// zugeordnet werden dürfen: ihr Bereich ist der Ordner oder ein Vorfahr. (ID, Anzeige, Art),
    /// sortiert nach Anzeige.
    pub fn cred_choices(&self, proto: Option<Protocol>, folder_id: &str) -> Vec<(String, String, Protocol)> {
        let mut v: Vec<(String, String, Protocol)> = self
            .creds
            .iter()
            .filter(|c| c.is_group && proto.is_none_or(|p| c.protocol == p) && self.in_scope(&c.scope, folder_id))
            .map(|c| (c.id.clone(), self.scoped_label(&c.name, &c.scope), c.protocol))
            .collect();
        v.sort_by(|a, b| natural_cmp(&a.1, &b.1));
        v
    }

    /// Wie `cred_choices` für Gruppeneinstellungen.
    pub fn profile_choices(&self, proto: Option<Protocol>, folder_id: &str) -> Vec<(String, String, Protocol)> {
        let mut v: Vec<(String, String, Protocol)> = self
            .profiles
            .iter()
            .filter(|p| p.is_group && proto.is_none_or(|x| p.protocol == x) && self.in_scope(&p.scope, folder_id))
            .map(|p| (p.id.clone(), self.scoped_label(&p.name, &p.scope), p.protocol))
            .collect();
        v.sort_by(|a, b| natural_cmp(&a.1, &b.1));
        v
    }

    /// Wirksame Einstellungen: eigene/Gruppe, sonst vom nächsten Ordner mit passender Gruppe.
    /// Zuordnungen außerhalb ihres Bereichs zählen nicht.
    pub fn effective_settings(&self, c: &Connection) -> ProtoSettings {
        if let Some(p) = c.setting.as_deref().and_then(|id| self.profile(id)) {
            if p.protocol == c.protocol && self.in_scope(&p.scope, &c.parent) {
                return p.data.clone();
            }
        }
        self.inherited_settings(&c.parent, c.protocol).unwrap_or_else(|| self.fallback_settings(c.protocol))
    }

    /// Was ohne jede Einstellung gilt. VNC: ist ein Pfad zum TightVNC-Viewer eingerichtet, bleibt es
    /// dabei (so liefen diese Verbindungen bisher), sonst der eingebaute Viewer.
    pub fn fallback_settings(&self, protocol: Protocol) -> ProtoSettings {
        let mut s = ProtoSettings::default_for(protocol);
        if let ProtoSettings::Vnc(v) = &mut s {
            let cfg: VncConfig = self.db.get_config(Protocol::Vnc);
            v.builtin = cfg.tightvnc_path.trim().is_empty();
        }
        s
    }

    pub fn inherited_settings(&self, parent: &str, protocol: Protocol) -> Option<ProtoSettings> {
        self.inherited_settings_from(parent, protocol).map(|(_, p)| p.data.clone())
    }

    /// Welche Einstellungen ein Eintrag in `parent` erbt und von welchem Ordner.
    pub fn inherited_settings_from(&self, parent: &str, protocol: Protocol) -> Option<(&Folder, &SettingProfile)> {
        self.inherit_chain(parent).into_iter().find_map(|f| {
            f.settings.iter().filter_map(|id| self.profile(id)).find(|p| p.protocol == protocol && self.in_scope(&p.scope, &f.id)).map(|p| (f, p))
        })
    }

    pub fn effective_credential(&self, c: &Connection) -> Option<Credential> {
        if let Some(p) = c.credential.as_deref().and_then(|id| self.cred(id)) {
            if self.in_scope(&p.scope, &c.parent) {
                return Some(p.clone());
            }
        }
        self.inherited_credential(&c.parent, c.protocol)
    }

    pub fn inherited_credential(&self, parent: &str, protocol: Protocol) -> Option<Credential> {
        self.inherited_credential_from(parent, protocol).map(|(_, c)| c.clone())
    }

    /// Wie `inherited_settings_from` für die Anmeldedaten.
    pub fn inherited_credential_from(&self, parent: &str, protocol: Protocol) -> Option<(&Folder, &Credential)> {
        self.inherit_chain(parent).into_iter().find_map(|f| {
            f.credentials.iter().filter_map(|id| self.cred(id)).find(|c| c.protocol == protocol && self.in_scope(&c.scope, &f.id)).map(|c| (f, c))
        })
    }

    /// Externe Programme, die ein Eintrag in `parent` von den Ordnern bekommt (außen zuerst, so
    /// laufen sie auch), je mit dem Ordner.
    pub fn inherited_apps(&self, parent: &str, before: bool) -> Vec<(i64, &Folder)> {
        let chain = self.inherit_chain(parent);
        chain.into_iter().rev().flat_map(|f| (if before { &f.apps_before } else { &f.apps_after }).iter().map(move |id| (*id, f))).collect()
    }

    /// Von wo ein Ordner selbst erbt: sein Elternordner. `None`, wo die Vererbung mit ihm beginnt
    /// (Wurzel, persönlicher und übernommener Bereich, siehe `inherit_chain`).
    pub fn inherits_above<'a>(&self, f: &'a Folder) -> Option<&'a str> {
        (!same_id(&f.id, ROOT_FOLDER) && !self.is_personal_root(&f.id) && !f.taken_over).then_some(f.parent.as_str())
    }

    /// Externe Programme vor/nach dem Verbinden: eigene plus die der Ordner (außen zuerst), im
    /// persönlichen Bereich nur bis zum Bereich.
    pub fn effective_apps(&self, c: &Connection, before: bool) -> Vec<ExtApp> {
        let mut ids: Vec<i64> = self.inherited_apps(&c.parent, before).into_iter().map(|(id, _)| id).collect();
        ids.extend(if before { &c.apps_before } else { &c.apps_after });
        let mut seen = std::collections::HashSet::new();
        ids.retain(|id| seen.insert(*id));
        ids.into_iter().filter_map(|id| self.app_by_id(id).cloned()).collect()
    }

    // ---- Speichern -------------------------------------------------------------
    /// Mehrere Änderungen als ein Vorgang: alles oder nichts, am Server ein Upload und eine Fassung.
    /// Ein Speicherfehler darin (auch aus `save_conn` und Verwandten) macht alles rückgängig und kommt
    /// als `Err` zurück, ohne eigenen Dialog. Verschachtelt gehört der innere zum äußeren.
    pub fn grouped<T>(&mut self, f: impl FnOnce(&mut App) -> Result<T, Fault>) -> Result<T, Fault> {
        if self.in_group {
            let r = f(self);
            return match self.group_err.clone() {
                Some(e) => Err(e),
                None => r,
            };
        }
        self.db.begin_group()?;
        if self.db.changed_elsewhere() {
            self.reload_all();
        }
        let r = self.collect_group(f);
        let end = self.db.end_group(r.is_ok());
        let r = r.and_then(|v| end.map(|_| v));
        if r.is_err() || self.db.changed_elsewhere() {
            self.reload_all();
        }
        r
    }

    pub(crate) fn in_group(&self) -> bool {
        self.in_group
    }

    /// `f` mit gesammelten Speicherfehlern: der erste kommt als `Err` zurück, ohne eigenen Dialog.
    pub(crate) fn collect_group<T>(&mut self, f: impl FnOnce(&mut App) -> Result<T, Fault>) -> Result<T, Fault> {
        self.in_group = true;
        self.group_err = None;
        let r = f(self);
        self.in_group = false;
        self.group_err.take().map(Err).unwrap_or(r)
    }

    /// Kam beim Speichern oder beim Nachsehen die Änderung eines anderen PCs mit, die Ansicht neu laden.
    fn adopt_foreign(&mut self) {
        if !self.in_group && self.db.changed_elsewhere() {
            self.reload_all();
        }
    }

    /// `work` in einem eigenen Thread, danach `done` mit dem Ergebnis in der Oberfläche.
    pub fn in_background<R: Send + 'static>(&mut self, work: impl FnOnce() -> R + Send + 'static, done: impl FnOnce(&mut App, R) + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
        let mut done = Some(done);
        self.jobs.push(Box::new(move |app| match rx.try_recv() {
            Ok(r) => {
                if let Some(f) = done.take() {
                    f(app, r);
                }
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            // Thread abgestürzt: es kommt nichts mehr
            Err(std::sync::mpsc::TryRecvError::Disconnected) => true,
        }));
    }

    /// Fertige Hintergrundarbeiten abholen, einmal je Bild.
    pub fn poll_jobs(&mut self) {
        let mut open = std::mem::take(&mut self.jobs);
        open.retain_mut(|j| !j(self));
        // `done` kann selbst neue angestoßen haben
        open.append(&mut self.jobs);
        self.jobs = open;
    }

    /// Den Ort einer vorhandenen Verbindung ändert nur `move_connection`: der Speicher behält ihn,
    /// die Liste hier ebenso.
    /// Gelungen? Einen Fehler meldet schon `store_err`.
    pub fn save_conn(&mut self, mut c: Connection) -> bool {
        let r = self.db.save_connection(&c);
        if !self.store_err(r) {
            return false;
        }
        if let Some(e) = self.conn_mut(&c.id) {
            c.parent = std::mem::take(&mut e.parent);
            *e = c;
        } else {
            self.conns.push(c);
        }
        self.adopt_foreign();
        true
    }

    /// Wie `save_conn`: den Elternordner eines vorhandenen Ordners ändert nur `move_folder`.
    pub fn save_folder(&mut self, mut f: Folder) -> bool {
        let r = self.db.save_folder(&f);
        if !self.store_err(r) {
            return false;
        }
        if let Some(e) = self.folder_mut(&f.id) {
            f.parent = std::mem::take(&mut e.parent);
            *e = f;
        } else {
            self.folders.push(f);
        }
        self.adopt_foreign();
        true
    }

    /// Zugangsdaten speichern; gelungen? Einen Fehler meldet schon `store_err`.
    pub fn save_cred(&mut self, c: Credential) -> bool {
        let r = self.db.save_credential(&c);
        if !self.store_err(r) {
            return false;
        }
        if let Some(e) = self.creds.iter_mut().find(|x| same_id(&x.id, &c.id)) {
            *e = c;
        } else {
            self.creds.push(c);
        }
        self.adopt_foreign();
        true
    }

    /// Einstellungen speichern; gelungen? Einen Fehler meldet schon `store_err`.
    pub fn save_profile(&mut self, p: SettingProfile) -> bool {
        let r = self.db.save_setting_profile(&p);
        if !self.store_err(r) {
            return false;
        }
        if let Some(e) = self.profiles.iter_mut().find(|x| same_id(&x.id, &p.id)) {
            *e = p;
        } else {
            self.profiles.push(p);
        }
        self.adopt_foreign();
        true
    }

    pub fn delete_cred(&mut self, id: &str) -> bool {
        let r = self.db.delete_credential(id);
        let ok = self.store_err(r);
        if ok {
            self.reload_all();
        }
        ok
    }

    pub fn delete_profile(&mut self, id: &str) -> bool {
        let r = self.db.delete_setting_profile(id);
        let ok = self.store_err(r);
        if ok {
            self.reload_all();
        }
        ok
    }

    /// Löschen = als gelöscht markieren (wiederherstellbar über Bearbeiten > Einträge wiederherstellen),
    /// wartend und ohne Rückfrage. Im Baum `delete_undoable`.
    pub fn delete_node(&mut self, node: &Node) {
        let r = self.grouped(|app| app.bin_node(node));
        if self.saved_ok(r).is_some() && self.selected.as_ref() == Some(node) {
            self.selected = None;
        }
    }

    /// Der Eintrag und alles darunter in den Papierkorb, nur innerhalb eines Vorgangs.
    fn bin_node(&mut self, node: &Node) -> Result<(), Fault> {
        if let Node::Folder(id) = node {
            if same_id(id, ROOT_FOLDER) {
                return Ok(());
            }
            // Liegen darunter Ordner, die das Konto nicht sieht, bliebe ein Teil hängen
            if let Some(Err(e)) = self.db.file().map(|f| f.check_delete_folder(id)) {
                return Err(e);
            }
        }
        // Inhalt vor dem Ordner
        for n in self.live_below(node).into_iter().rev() {
            match n {
                Node::Conn(id) => {
                    if let Some(mut c) = self.conn(&id).cloned() {
                        c.deleted = true;
                        self.save_conn(c);
                    }
                }
                Node::Folder(id) => {
                    if let Some(mut f) = self.folder(&id).cloned() {
                        f.deleted = true;
                        self.save_folder(f);
                    }
                }
            }
        }
        Ok(())
    }

    /// Der Eintrag und alles darunter, was nicht schon gelöscht ist, Ordner vor ihrem Inhalt.
    pub(crate) fn live_below(&self, node: &Node) -> Vec<Node> {
        let mut out = Vec::new();
        let mut open = vec![node.clone()];
        while let Some(n) = open.pop() {
            let live = match &n {
                Node::Conn(id) => self.conn(id).is_some_and(|c| !c.deleted),
                Node::Folder(id) => self.folder(id).is_some_and(|f| !f.deleted),
            };
            if !live {
                continue;
            }
            if let Node::Folder(id) = &n {
                open.extend(self.conns.iter().filter(|c| same_id(&c.parent, id)).map(|c| Node::Conn(c.id.clone())));
                open.extend(self.folders.iter().filter(|f| same_id(&f.parent, id) && !same_id(&f.id, ROOT_FOLDER)).map(|f| Node::Folder(f.id.clone())));
            }
            out.push(n);
        }
        out
    }

    /// Name eines Eintrags, für Meldungen zum Speichern.
    pub(crate) fn node_name(&self, node: &Node) -> String {
        match node {
            Node::Conn(id) => self.conn(id).map(|c| c.name.clone()),
            Node::Folder(id) => self.folder(id).map(|f| f.title().to_string()),
        }
        .unwrap_or_default()
    }

    /// Eintrag mit Umfang, etwa "Ordner 'Kunden' mit 34 Verbindungen und einem Unterordner".
    pub fn describe(&self, node: &Node) -> String {
        let id = match node {
            Node::Conn(id) => return format!("'{}'", self.conn(id).map(|c| c.name.as_str()).unwrap_or_default()),
            Node::Folder(id) => id,
        };
        let name = self.folder(id).map(|f| f.title().to_string()).unwrap_or_default();
        let below = self.live_below(node);
        let conns = below.iter().filter(|n| matches!(n, Node::Conn(_))).count();
        let folders = (below.len() - conns).saturating_sub(1);
        let mut parts = Vec::new();
        match conns {
            0 => {}
            1 => parts.push(t("einer Verbindung", "one connection").to_string()),
            n => parts.push(tf("{} Verbindungen", "{} connections", &[&n.to_string()])),
        }
        match folders {
            0 => {}
            1 => parts.push(t("einem Unterordner", "one subfolder").to_string()),
            n => parts.push(tf("{} Unterordnern", "{} subfolders", &[&n.to_string()])),
        }
        if parts.is_empty() {
            return tf("Ordner '{}' (leer)", "folder '{}' (empty)", &[&name]);
        }
        tf("Ordner '{}' mit {}", "folder '{}' with {}", &[&name, &parts.join(t(" und ", " and "))])
    }

    /// Löschen im Baum nach der Rückfrage, danach rücknehmbar. `seen`: was dabei darin lag
    /// (`live_below`). Kam bis zum Speichern etwas dazu, wird nichts gelöscht, sondern neu gefragt.
    pub fn delete_undoable(&mut self, node: &Node, seen: Vec<Node>) {
        let what = self.describe(node);
        self.undo_ids += 1;
        let id = self.undo_ids;
        self.undo_delete.push(DeleteStep { id, pending: true, undoing: false, what: what.clone(), node: node.clone(), nodes: Vec::new(), status: String::new() });
        if self.undo_delete.len() > 20 {
            self.undo_delete.remove(0);
        }
        let (n, n2) = (node.clone(), node.clone());
        self.save_later(
            &self.node_name(node),
            move |app| {
                let now = app.live_below(&n);
                if now.iter().any(|x| !seen.contains(x)) {
                    return Ok(None);
                }
                if let Some(why) = crate::mainui::delete_refusal(app, &n).filter(|_| !now.is_empty()) {
                    return Err(if why.is_empty() { crate::dbfile::rings::read_only().into() } else { why.into() });
                }
                app.bin_node(&n)?;
                let nodes: Vec<Node> = now.into_iter().filter(|x| app.is_binned(x)).collect();
                if let Some(s) = app.undo_delete.iter_mut().find(|s| s.id == id) {
                    s.nodes = nodes.clone();
                    s.pending = false;
                }
                Ok(Some(nodes))
            },
            move |app, r| {
                match r {
                    Ok(Some(nodes)) if !nodes.is_empty() => {
                        for c in nodes.iter().rev().filter(|x| matches!(x, Node::Conn(_))) {
                            let name = app.node_name(c);
                            app.log("Info", &format!("{} -> {name}", t("Gelöscht", "Deleted")), "Remoteject.Delete");
                        }
                        if matches!(n2, Node::Folder(_)) {
                            app.log("Info", &format!("{} -> {what}", t("Gelöscht", "Deleted")), "Remoteject.Delete");
                        }
                        if app.selected.as_ref() == Some(&n2) {
                            app.selected = None;
                        }
                        let status = app.status.clone();
                        if let Some(s) = app.undo_delete.iter_mut().find(|s| s.id == id) {
                            s.status = status;
                        }
                        return;
                    }
                    Ok(None) => crate::mainui::confirm_delete(app, n2),
                    r => {
                        app.saved_ok(r);
                    }
                }
                // Nichts gelöscht: ein wartendes "Rückgängig" dazu holt dann auch nichts zurück
                app.undo_delete.retain(|s| s.id != id);
            },
        );
    }

    fn is_binned(&self, n: &Node) -> bool {
        match n {
            Node::Conn(id) => self.conn(id).is_some_and(|c| c.deleted),
            Node::Folder(id) => self.folder(id).is_some_and(|f| f.deleted),
        }
    }

    /// Jüngstes Löschen, von dem noch etwas zurückzuholen ist (nicht inzwischen bereinigt oder von
    /// Hand wiederhergestellt), auch eines, das noch gespeichert wird.
    pub fn undo_step(&self) -> Option<&DeleteStep> {
        self.undo_delete.iter().rfind(|s| !s.undoing && (s.pending || s.nodes.iter().any(|n| self.is_binned(n))))
    }

    /// Was ein Schritt zurückholt, und ob das Konto das darf. Ein inzwischen gelöschter Ordner darüber
    /// kommt mit, sonst wäre nichts zu sehen.
    fn undo_plan(&self, step: &DeleteStep) -> (Vec<Node>, bool) {
        let parent = match &step.node {
            Node::Conn(id) => self.conn(id).map(|c| c.parent.clone()),
            Node::Folder(id) => self.folder(id).map(|f| f.parent.clone()),
        };
        let above: Vec<Node> = parent.map(|p| self.ancestors(&p).iter().filter(|f| f.deleted).map(|f| Node::Folder(f.id.clone())).collect()).unwrap_or_default();
        let back: Vec<Node> = above.into_iter().chain(step.nodes.iter().filter(|n| self.is_binned(n)).cloned()).collect();
        let allowed = back.iter().all(|n| {
            let place = match n {
                Node::Conn(id) => self.conn(id).map(|c| c.parent.clone()).unwrap_or_default(),
                Node::Folder(id) => id.clone(),
            };
            self.can_edit_in(&place)
        });
        (back, allowed)
    }

    /// Holt genau das zurück, was der jüngste Schritt gelöscht hat: schon vorher Gelöschtes im selben
    /// Ordner bleibt weg. Der Klick gilt diesem einen Löschen, auch wenn es noch gespeichert wird:
    /// scheitert es, passiert nichts, statt dass ein älteres zurückkommt.
    pub fn undo_last_delete(&mut self) {
        let title = t("Löschen rückgängig", "Undo delete");
        let Some(step) = self.undo_step().cloned() else { return };
        let id = step.id;
        if !step.pending && !self.undo_plan(&step).1 {
            return self.error(title, &crate::dbfile::rings::read_only());
        }
        if let Some(s) = self.undo_delete.iter_mut().find(|s| s.id == id) {
            s.undoing = true;
        }
        self.save_later(
            &self.node_name(&step.node),
            move |app| {
                let Some(step) = app.undo_delete.iter().find(|s| s.id == id).cloned() else { return Ok(None) };
                let (back, allowed) = app.undo_plan(&step);
                if !allowed {
                    return Err(crate::dbfile::rings::read_only().into());
                }
                let gone = step.nodes.iter().filter(|n| !app.exists(n)).count();
                if !step.nodes.iter().any(|n| app.is_binned(n)) {
                    return Ok(None);
                }
                for n in &back {
                    match n {
                        Node::Conn(id) => {
                            if let Some(mut c) = app.conn(id).cloned() {
                                c.deleted = false;
                                app.save_conn(c);
                            }
                        }
                        Node::Folder(id) => {
                            if let Some(mut f) = app.folder(id).cloned() {
                                f.deleted = false;
                                app.save_folder(f);
                            }
                        }
                    }
                }
                Ok(Some((step, gone)))
            },
            move |app, r| {
                match r {
                    Err(e) => {
                        // Bleibt angeboten
                        if let Some(s) = app.undo_delete.iter_mut().find(|s| s.id == id) {
                            s.undoing = false;
                        }
                        app.save_failed(&e);
                    }
                    Ok(done) => {
                        app.undo_delete.retain(|s| s.id != id);
                        let Some((step, gone)) = done else { return };
                        app.log("Info", &format!("{} -> {}", t("Wiederhergestellt", "Restored"), step.what), "Remoteject.UndoDelete");
                        if gone > 0 {
                            app.info(title, &tf("{} Einträge ließen sich nicht zurückholen, sie sind inzwischen endgültig entfernt.", "{} entries could not be restored, they have been permanently removed in the meantime.", &[&gone.to_string()]));
                        }
                        if app.exists(&step.node) {
                            app.selected = Some(step.node);
                            app.selected_fav = false;
                            app.tree_scroll = true;
                        }
                    }
                }
            },
        );
    }

    fn exists(&self, n: &Node) -> bool {
        match n {
            Node::Conn(id) => self.conn(id).is_some(),
            Node::Folder(id) => self.folder(id).is_some(),
        }
    }

    // ---- Log und Statuszeile ---------------------------------------------------
    pub fn log(&mut self, class: &str, message: &str, target: &str) {
        self.db.log(class, message, target);
        self.log_rev += 1;
        self.set_status(class, message);
        // Ein offenes Logbuch zeigt den Eintrag, auch wenn er nach dessen Zeichnen kam
        self.ctx.request_repaint();
    }

    /// Meldung in der Statuszeile wie bei `log`, ohne Eintrag im Logbuch.
    pub fn set_status(&mut self, class: &str, message: &str) {
        let now = chrono::Local::now().format("%Y/%m/%d %H:%M:%S%.3f");
        // Zeilenumbrüche werden zu Leerzeichen
        self.status = format!("{now} - ({class}) {}", message.replace('\n', " ").replace('\r', ""));
    }

    /// Steht genau diese Meldung schon da?
    fn has_message(&self, title: &str, text: &str) -> bool {
        self.dialogs.iter().chain(&self.new_dialogs).any(|d| d.is_message(title, text))
    }

    pub fn info(&mut self, title: &str, text: &str) {
        if self.has_message(title, text) {
            return;
        }
        self.new_dialogs.push(Box::new(MsgBox { title: title.into(), text: text.into(), glyph: Glyph::Info, yes_no: false, on_yes: None }));
    }

    pub fn error(&mut self, title: &str, text: &str) {
        if self.has_message(title, text) {
            return;
        }
        self.new_dialogs.push(Box::new(MsgBox { title: title.into(), text: text.into(), glyph: Glyph::Error, yes_no: false, on_yes: None }));
    }

    /// Meldet einen Schreibfehler des Speichers: Fehlerdialog und Ansicht neu laden, damit nichts
    /// Ungespeichertes stehen bleibt. Gibt `true` zurück, wenn alles in Ordnung war.
    pub fn store_err(&mut self, r: Result<(), impl Into<Fault>>) -> bool {
        match r.map_err(Into::into) {
            Ok(()) => true,
            // Im gemeinsamen Vorgang meldet ihn, wer ihn begonnen hat; neu geladen wird am Ende
            Err(e) if self.in_group => {
                self.group_err.get_or_insert(e);
                false
            }
            Err(e) => {
                self.error(t("Speichern fehlgeschlagen", "Saving failed"), &e);
                self.reload_all();
                false
            }
        }
    }

    pub fn ask(&mut self, title: &str, text: &str, on_yes: Callback) {
        self.new_dialogs.push(Box::new(MsgBox { title: title.into(), text: text.into(), glyph: Glyph::Help, yes_no: true, on_yes: Some(on_yes) }));
    }

    pub fn open_dialog(&mut self, d: Box<dyn DialogView>) {
        self.new_dialogs.push(d);
    }

    /// Öffnet eine Ansicht als Tab (oder aktiviert sie, wenn schon offen).
    pub fn open_tab(&mut self, v: Box<dyn TabView>) {
        let key = v.key();
        if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::View(x) if x.key() == key)) {
            self.active_tab = i;
            return;
        }
        self.tabs.push(Tab::View(v));
        self.active_tab = self.tabs.len() - 1;
    }

    pub fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        if let Tab::Session { id } = &self.tabs[i] {
            let id = *id;
            #[cfg(windows)]
            if self.asks_unfinished(id) {
                return;
            }
            if self.sessions.get(id).map(|s| s.state != SessState::Closed).unwrap_or(false) {
                if self.logoff_instead(id) {
                    return;
                }
                self.sessions.close(id);
                // Der Tab verschwindet mit `SessEvent::Closed` aus dem nächsten `tick`
                if self.sessions.get(id).is_some_and(|s| s.state != SessState::Closed) {
                    return;
                }
            }
            self.sessions.remove(id);
        }
        self.remove_tab(i);
    }

    /// Dateitransfer mit offener Warteschlange oder nicht hochgeladenen Änderungen: vor dem Schließen
    /// fragen. `true`: es wird gefragt, geschlossen wird erst mit dem Ja.
    #[cfg(windows)]
    fn asks_unfinished(&mut self, id: u64) -> bool {
        let Some(s) = self.sessions.get(id) else { return false };
        let Some(why) = s.transfer.as_ref().filter(|x| !x.drop_ok).and_then(|x| x.unfinished()) else { return false };
        let name = s.spec.name.clone();
        let text = format!("{why}\n\n{}", t("Trotzdem schließen? Angefangenes bleibt als Teil liegen.", "Close anyway? Partial files stay where they are."));
        self.ask(
            &name,
            &text,
            Box::new(move |app: &mut App| {
                if let Some(x) = app.sessions.transfer_mut(id) {
                    x.drop_ok = true;
                }
                if let Some(i) = app.session_tab(id) {
                    app.close_tab(i);
                }
            }),
        );
        true
    }

    /// Ordner links merken, wenn die Verbindung keinen eigenen Startordner hat. `true`: neu.
    #[cfg(windows)]
    fn keep_transfer_dir(&mut self, id: u64) -> bool {
        let Some(x) = self.sessions.get(id).and_then(|s| s.transfer.as_ref()) else { return false };
        if !x.settings.local_dir.trim().is_empty() || x.local.path.is_empty() || self.db_reg.transfer_dir.as_ref() == Some(&x.local.path) {
            return false;
        }
        self.db_reg.transfer_dir = Some(x.local.path.clone());
        true
    }

    /// "Dateien öffnen": die SSH-Verbindung als Dateitransfer (SFTP) mit denselben Anmeldedaten in
    /// einem eigenen Tab. Gespeichert wird nichts, Programme vorher und nachher laufen nur beim Terminal.
    #[cfg(windows)]
    pub fn open_files(&mut self, conn_id: &str) {
        let Some(c) = self.conn(conn_id).filter(|c| !c.deleted).cloned() else { return };
        let spec = self.build_spec(&c, None);
        self.open_files_for(&spec);
    }

    /// Wie `open_files`, aus einer laufenden Terminal-Sitzung
    #[cfg(windows)]
    pub fn open_files_for(&mut self, spec: &LaunchSpec) {
        let Some(spec) = crate::transfer::files_spec(spec) else { return };
        self.tree_focus = false;
        if !self.cfg_bool("AllowMultiConnections") && self.show_connection(&spec.conn_id) {
            return;
        }
        let name = spec.name.clone();
        match self.sessions.start(spec, false) {
            Ok(id) => {
                self.tabs.push(Tab::Session { id });
                self.active_tab = self.tabs.len() - 1;
                if let Some(s) = self.sessions.get_mut(id) {
                    s.title = format!("{name} ({})", t("Dateien", "Files"));
                }
                self.log("Info", &format!("{} -> {name} ({})", t("Verbindung wird aufgebaut", "Connecting"), t("Dateien", "Files")), "Remoteject.Connect");
            }
            Err(e) => self.error(t("Verbindungsfehler", "Connection error"), &e),
        }
    }

    /// "Terminal in diesem Ordner" (Strg+P) aus einem Dateitransfer mit SFTP, immer das eingebaute.
    /// Aussehen und Mitschrift wie bei der SSH-Verbindung, sonst wie bei einer neuen im selben Ordner.
    #[cfg(windows)]
    pub fn open_shell_for(&mut self, id: u64) {
        let Some(conn) = self.sessions.transfer_mut(id).map(|x| x.conn_id().to_string()) else { return };
        let look = self.conn(&conn).cloned().map(|c| if c.protocol == Protocol::Putty { c } else { Connection::new(&c.parent, Protocol::Putty) });
        let look = match look.map(|c| self.effective_settings(&c)) {
            Some(ProtoSettings::Putty(p)) => p,
            _ => Default::default(),
        };
        let Some(spec) = self.sessions.transfer_mut(id).and_then(|x| x.shell_spec(look)) else {
            return self.error(t("Terminal", "Terminal"), t("Ein Terminal gibt es nur bei einer verbundenen SFTP-Sitzung.", "A terminal is only available for a connected SFTP session."));
        };
        self.tree_focus = false;
        let name = spec.name.clone();
        match self.sessions.start(spec, false) {
            Ok(id) => {
                self.tabs.push(Tab::Session { id });
                self.active_tab = self.tabs.len() - 1;
                if let Some(s) = self.sessions.get_mut(id) {
                    s.title = format!("{name} (Terminal)");
                }
                self.log("Info", &format!("{} -> {name} (Terminal)", t("Verbindung wird aufgebaut", "Connecting")), "Remoteject.Connect");
            }
            Err(e) => self.error(t("Verbindungsfehler", "Connection error"), &e),
        }
    }

    /// Bildschirmfoto (`REMOTEJECT_DIALOG=transfer`): Dateitransfer mit Beispieldaten, ohne Netz
    #[cfg(windows)]
    pub fn demo_transfer(&mut self) {
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Sftp);
        c.name = crate::i18n::sample("Webserver", "Web server").into();
        c.target = "srv-web01".into();
        let mut spec = self.build_spec(&c, None);
        spec.settings = ProtoSettings::Transfer(TransferSettings::default());
        spec.username = "admin".into();
        spec.password = String::new();
        let Some(tab) = crate::transfer::TransferTab::demo(&spec, &self.ctx) else { return };
        let Ok(id) = self.sessions.start(spec, false) else { return };
        self.tabs.push(Tab::Session { id });
        self.active_tab = self.tabs.len() - 1;
        if let Some(s) = self.sessions.get_mut(id) {
            s.title = c.name.clone();
            s.transfer = Some(Box::new(tab));
            s.state = SessState::Connected;
            s.connected_at = Some(Instant::now());
        }
    }

    /// "Beim Trennen Benutzer automatisch abmelden": abmelden statt trennen, die Sitzung endet dann von
    /// selbst. `false`: normal trennen, auch beim zweiten Mal (die Abmeldung hängt).
    fn logoff_instead(&mut self, id: u64) -> bool {
        let Some(s) = self.sessions.get_mut(id) else { return false };
        if s.spec.protocol != Protocol::Rdp || !s.spec.rdp_cfg.logoff_on_disconnect || s.state != SessState::Connected || s.logoff_requested.is_some() {
            return false;
        }
        s.logoff_requested = Some(Instant::now());
        s.user_closed = true;
        match self.logoff_session(id) {
            Ok(()) => true,
            Err(e) => {
                self.log("Error", &e, "Remoteject.Session.Logoff");
                false
            }
        }
    }

    /// Tab `i` aus der Leiste nehmen. Der aktive bleibt aktiv, auch wenn einer links davon wegfällt;
    /// fällt er selbst weg, rückt der rechte Nachbar nach.
    pub fn remove_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        self.tabs.remove(i);
        if i < self.active_tab {
            self.active_tab -= 1;
        }
        self.active_tab = self.active_tab.min(self.tabs.len().saturating_sub(1));
    }

    /// Tab der Sitzung `id`.
    pub fn session_tab(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| matches!(t, Tab::Session { id: x } if *x == id))
    }

    /// RDP-Sitzung abmelden: per Tastatur in der Sitzung (Win+R,
    /// "logoff") oder über die WTS-Schnittstelle des Servers.
    pub fn logoff_session(&mut self, id: u64) -> Result<(), String> {
        let Some(s) = self.sessions.get(id) else { return Err(t("Sitzung nicht gefunden", "Session not found").into()) };
        let spec = s.spec.clone();
        let hwnd = s.hwnd;
        let keyboard = spec.rdp_cfg.logoff_via_keyboard;
        // Eingebettetes Steuerelement: Tasten über dessen SendKeys direkt in die Sitzung. SendInput
        // ginge an den Container, und Win+R landete auf dem eigenen Rechner.
        #[cfg(windows)]
        if keyboard {
            if let Some(rdp) = self.sessions.get_mut(id).and_then(|s| s.rdp.as_mut()) {
                if !rdp.logoff_by_keyboard() {
                    return Err(t("Abmelden per Tastatur geht erst, wenn die Sitzung angemeldet ist.", "Log off via keyboard needs a signed-in session.").into());
                }
                self.log("Info", &format!("{} -> {}", t("Abgemeldet", "Logged off"), spec.name), "Remoteject.Session.Logoff");
                return Ok(());
            }
        }
        if let Some(h) = hwnd.filter(|_| keyboard) {
            std::thread::spawn(move || {
                crate::winutil::send_keys(h, "{WIN}r");
                std::thread::sleep(std::time::Duration::from_millis(1000));
                crate::winutil::type_text(h, &["shutdown /l", "{ENTER}"]);
            });
        } else {
            // Beim Schließen des Tabs (`close_tab`) sonst trennen, wenn das Abmelden scheitert
            self.logoff_on_server(&spec, move |app, e| {
                if app.sessions.get(id).is_some_and(|s| s.logoff_requested.is_some()) {
                    app.sessions.close(id);
                } else {
                    app.error(t("Abmelden", "Log off"), &e);
                }
            });
            return Ok(());
        }
        self.log("Info", &format!("{} -> {}", t("Abgemeldet", "Logged off"), spec.name), "Remoteject.Session.Logoff");
        Ok(())
    }

    pub fn active_session(&self) -> Option<u64> {
        match self.tabs.get(self.active_tab) {
            Some(Tab::Session { id }) => Some(*id),
            _ => None,
        }
    }

    // ---- Verbinden -------------------------------------------------------------
    pub fn tab_size_px(&self) -> (i32, i32) {
        let ppp = self.ctx.pixels_per_point();
        match self.tab_rect {
            Some(r) => ((r.width() * ppp) as i32, (r.height() * ppp) as i32),
            None => (1280, 900),
        }
    }

    /// Wie `build_spec_as_chosen`, mit der persönlichen RDP-Anzeige des Kontos über den Einstellungen.
    pub fn build_spec(&self, c: &Connection, cred_override: Option<&Credential>) -> LaunchSpec {
        let mut spec = self.build_spec_as_chosen(c, cred_override);
        if let ProtoSettings::Rdp(s) = &mut spec.settings {
            crate::rdp_personal::apply_personal(s, &self.prefs.rdp_default, crate::rdp_personal::exception_for(&self.prefs.rdp_exceptions, &c.id));
        }
        settle_rdp_cfg(&mut spec);
        spec
    }

    /// Popup einer Webseite als eigener Tab: ohne Anmeldedaten. Die Adresse bestimmt die Seite, und
    /// eingefüllt wird immer auch auf dem Host der eigenen Adresse; geerbt käme sonst die
    /// Webanmeldung des Wurzelordners auf eine fremde Seite.
    #[cfg(windows)]
    fn popup_spec(&self, c: &Connection) -> LaunchSpec {
        let mut spec = self.build_spec(c, None);
        spec.username.clear();
        spec.password.clear();
        spec.domain.clear();
        spec.cred_extra = CredentialExtra::default();
        spec.has_cred = false;
        spec
    }

    /// Ohne persönliche Schicht (Verbinden mit einer gewählten Gruppeneinstellung).
    pub fn build_spec_as_chosen(&self, c: &Connection, cred_override: Option<&Credential>) -> LaunchSpec {
        let settings = self.effective_settings(c);
        let cred = cred_override.cloned().or_else(|| self.effective_credential(c));
        let (username, password, domain, mut extra) = match &cred {
            Some(cr) => (cr.username.clone(), cr.password.clone(), cr.domain.clone(), cr.extra.clone()),
            None => (String::new(), String::new(), String::new(), CredentialExtra::default()),
        };
        // Die Felder gehören zur Seite, also auch bei "Verbinden mit" einer anderen Anmeldung
        if let Some(form) = c.additional.web_form.as_ref().filter(|_| c.protocol == Protocol::Web) {
            form.apply(&mut extra);
        }
        let mut spec = LaunchSpec {
            conn_id: c.id.clone(),
            name: c.name.clone(),
            host: c.target.clone(),
            protocol: c.protocol,
            settings,
            username,
            password,
            domain,
            cred_extra: extra,
            tab_size: self.tab_size_px(),
            rdp_cfg: self.db.get_config(Protocol::Rdp),
            vnc_cfg: self.db.get_config(Protocol::Vnc),
            putty_cfg: self.db.get_config(Protocol::Putty),
            hyperv_vm: if c.additional.hyperv_vm.is_empty() { None } else { Some(c.additional.hyperv_vm.clone()) },
            mac: c.mac.clone(),
            description: c.description.clone(),
            extra: {
                let mut v: Vec<NameValue> = self.folder(&c.parent).map(|f| f.extra.clone()).unwrap_or_default();
                v.extend(c.extra.iter().cloned());
                v
            },
            conn_extra: c.extra.clone(),
            has_cred: cred.is_some(),
            may_reveal: self.may_reveal_in(&c.parent),
            start_dir: String::new(),
        };
        settle_rdp_cfg(&mut spec);
        spec
    }

    /// Tabtext nach Option "Tab Verbindungs Prefix" (TabPrefix: NoPrefix, Folder, Credential, Setting).
    pub fn tab_title(&self, c: &Connection) -> String {
        match self.cfg_str("TabNamePrefix").as_str() {
            "Folder" => match self.folder(&c.parent) {
                Some(f) => format!("{}\\{}", f.title(), c.name),
                None => c.name.clone(),
            },
            "Credential" => match self.effective_credential(c) {
                Some(cr) if cr.is_group => format!("{} ({})", c.name, cr.name),
                Some(cr) if !cr.username.is_empty() => format!("{} ({})", c.name, cr.username),
                _ => c.name.clone(),
            },
            "Setting" => match c.setting.as_deref().and_then(|id| self.profile(id)) {
                Some(p) if p.is_group && self.in_scope(&p.scope, &c.parent) => format!("{} ({})", c.name, p.name),
                _ => c.name.clone(),
            },
            _ => c.name.clone(),
        }
    }

    /// Hauptfenster nach vorn (zweiter Programmstart, zurückgeholte Sitzung): versteckt
    /// (Infobereich) wie dessen "Anzeigen", sonst aus der Minimierung holen und aktivieren.
    pub fn raise_main(&self) {
        let Some(h) = self.host_hwnd else { return };
        if !crate::tray::show_if_hidden(h) {
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    /// Bildschirmfoto (`REMOTEJECT_DIALOG=rdpdetached`): erste RDP-Verbindung der Demo als gelöste
    /// Sitzung im aktiven Tab. Verbindet nie, ihr Fenster bleibt unsichtbar (`RdpAx::offline`).
    #[cfg(windows)]
    pub fn demo_rdp_detached(&mut self) {
        let Some(c) = self.conns.iter().find(|c| !c.deleted && c.protocol == Protocol::Rdp).cloned() else { return };
        let mut spec = self.build_spec(&c, None);
        spec.settings = ProtoSettings::Rdp(RdpSettings { display: RdpDisplay::Tab, ..Default::default() });
        let Ok(id) = self.sessions.start_offline(spec) else { return };
        self.sessions.undock(id);
        self.tabs.push(Tab::Session { id });
        self.active_tab = self.tabs.len() - 1;
        let title = self.tab_title(&c);
        if let Some(s) = self.sessions.get_mut(id) {
            s.title = title;
        }
    }

    /// Bildschirmfoto (`REMOTEJECT_DIALOG=rdpresolution`): erste RDP-Verbindung der Demo im Tab, als wäre
    /// sie mit 1400x1050 angemeldet (Anzeige der Auflösung rechts in der Menüzeile). Verbindet nie.
    #[cfg(windows)]
    pub fn demo_rdp_resolution(&mut self) {
        let Some(c) = self.conns.iter().find(|c| !c.deleted && c.protocol == Protocol::Rdp).cloned() else { return };
        let mut spec = self.build_spec(&c, None);
        spec.settings = ProtoSettings::Rdp(RdpSettings { display: RdpDisplay::TabKeepResolution, ..Default::default() });
        let Ok(id) = self.sessions.start_offline(spec) else { return };
        self.tabs.push(Tab::Session { id });
        self.active_tab = self.tabs.len() - 1;
        let title = self.tab_title(&c);
        if let Some(s) = self.sessions.get_mut(id) {
            s.title = title;
            if let Some(r) = s.rdp.as_mut() {
                r.set_demo_resolution((1400, 1050));
            }
        }
    }

    /// Bildschirmfoto (`REMOTEJECT_DIALOG=terminal`): SSH-Sitzung im eingebauten Terminal mit festem
    /// Beispieltext, ohne Prozess und ohne Netz. Verbindet nie.
    #[cfg(windows)]
    pub fn demo_terminal(&mut self) {
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Putty);
        c.name = crate::i18n::sample("Linux-Server", "Linux server").into();
        c.target = "srv-linux01.example.invalid".into();
        let mut spec = self.build_spec(&c, None);
        spec.settings = ProtoSettings::Putty(PuttySettings { builtin: Some(true), ..Default::default() });
        spec.username = "admin".into();
        let Ok(id) = self.sessions.start_demo_term(spec) else { return };
        self.tabs.push(Tab::Session { id });
        self.active_tab = self.tabs.len() - 1;
        if let Some(s) = self.sessions.get_mut(id) {
            s.title = c.name.clone();
        }
    }

    /// Foto (`REMOTEJECT_DIALOG=overviewempty`): Übersicht ohne Sitzung, mit Favoriten und Benutztem.
    pub fn demo_overview_empty(&mut self) {
        let ids: Vec<String> = self.conns.iter().filter(|c| !c.deleted).map(|c| c.id.clone()).collect();
        for id in ids.iter().step_by(3) {
            self.set_favorite(id, true);
        }
        for (i, id) in ids.iter().enumerate().take(6) {
            if let Some(c) = self.conns.iter_mut().find(|c| same_id(&c.id, id)) {
                c.last_connection = Some(format!("2026-12-2{} 1{}:20:00.0000000", 1 - i / 3, 5 - i % 3));
            }
            self.ping_results.insert(id.clone(), (i % 3 != 1).then_some(4 + i as u32 * 3));
        }
        self.open_tab(Box::new(crate::tabs::overview::OverviewTab::default()));
    }

    /// Bildschirmfoto (`REMOTEJECT_DIALOG=overview`): die Übersicht mit einer Sitzung ohne Verbindung,
    /// deren Verbindung nur im Speicher das Server-Icon bekommt (Kachel und Erreichbarkeit zeigen
    /// das Icon der Verbindung).
    #[cfg(windows)]
    pub fn demo_overview(&mut self) {
        if let Some(c) = self.conns.iter_mut().find(|c| !c.deleted && c.protocol == Protocol::Rdp) {
            c.icon = crate::icons::ICON_SERVER.to_string();
            let c = c.clone();
            let spec = self.build_spec(&c, None);
            if let Ok(id) = self.sessions.start_offline(spec) {
                self.tabs.push(Tab::Session { id });
                if let Some(s) = self.sessions.get_mut(id) {
                    s.title = c.name.clone();
                }
            }
        }
        self.open_tab(Box::new(crate::tabs::overview::OverviewTab::default()));
    }

    /// Foto (`REMOTEJECT_DIALOG=vnclive`): echte VNC-Sitzung im eingebauten Viewer zu 127.0.0.1 am Port aus
    /// `REMOTEJECT_VNC_PORT`, Kennwort aus `REMOTEJECT_VNC_PASSWORD` (Testserver: `vnc::livetest::serve`). Die
    /// Verbindung steht nur in der Demo-Datenbank.
    #[cfg(windows)]
    pub fn demo_vnc_live(&mut self) {
        let Some(port) = std::env::var("REMOTEJECT_VNC_PORT").ok().and_then(|p| p.parse().ok()).filter(|_| self.demo.is_some()) else { return };
        let mut p = SettingProfile::new(Protocol::Vnc, false);
        p.data = ProtoSettings::Vnc(VncSettings { port, shared: true, ..Default::default() });
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Vnc);
        c.name = crate::i18n::sample("Linux-Server", "Linux server").into();
        c.target = "127.0.0.1".into();
        c.setting = Some(p.id.clone());
        let mut cred = Credential::new(Protocol::Vnc, false);
        cred.password = std::env::var("REMOTEJECT_VNC_PASSWORD").unwrap_or_default();
        self.save_profile(p);
        self.save_conn(c.clone());
        self.connect(&c.id, Some(cred));
    }

    /// Bildschirmfoto (`REMOTEJECT_DIALOG=weblive`): Webseite unter `REMOTEJECT_WEB_URL` mit Adressleiste.
    #[cfg(windows)]
    pub fn demo_web_live(&mut self) {
        let Some(url) = std::env::var("REMOTEJECT_WEB_URL").ok().filter(|_| self.demo.is_some()) else { return };
        let mut p = SettingProfile::new(Protocol::Web, false);
        p.data = ProtoSettings::Web(WebSettings { address_bar: true, private_mode: true, ..Default::default() });
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
        c.name = "Intranet".into();
        c.target = url;
        c.setting = Some(p.id.clone());
        self.save_profile(p);
        self.save_conn(c.clone());
        self.connect(&c.id, None);
    }

    /// Verbindung öffnen. `cred` = "Verbinden mit" andere Anmeldedaten.
    /// Verbindung vom Programmaufruf (Desktopverknüpfung, Sprungliste, .rdpm) starten. Gibt es sie in
    /// der offenen Datenbank nicht, sagt eine Meldung warum, statt dass nichts passiert.
    pub fn connect_start(&mut self, conn_id: &str) {
        let text = match self.conn(conn_id) {
            Some(c) if !c.deleted => return self.connect(conn_id, None),
            Some(c) => tf("Die Verbindung \"{}\" ist gelöscht.", "The connection \"{}\" has been deleted.", &[&c.name]),
            None => tf(
                "Die Verbindung gibt es in der Datenbank \"{}\" nicht. Sie gehört zu einer anderen Datenbank, wurde gelöscht oder ist für dieses Konto nicht freigegeben.",
                "The connection does not exist in the database \"{}\". It belongs to another database, has been deleted or is not shared with this account.",
                &[&self.db_name()],
            ),
        };
        self.error(t("Verbindung starten", "Start connection"), &text);
    }

    pub fn connect(&mut self, conn_id: &str, cred: Option<Credential>) {
        // Gelöschtes verbindet nicht, auch nicht über Reconnect oder die Sprungliste
        let Some(c) = self.conn(conn_id).filter(|c| !c.deleted).cloned() else { return };
        // Die Sitzung (oder ihr Tab) bekommt die Tasten, nicht mehr der Baum
        self.tree_focus = false;
        if c.additional.is_hyperv_host && c.additional.hyperv_vm.is_empty() {
            self.open_tab(Box::new(crate::tabs::hyperv::HyperVTab::new(&c)));
            return;
        }
        if !self.cfg_bool("AllowMultiConnections") && (self.launching.iter().any(|x| same_id(x, &c.id)) || self.show_connection(&c.id)) {
            return;
        }
        self.launch(c, cred, None, true);
    }

    /// Sitzung starten, der eine Weg für "Verbinden" und "Verbinden mit": erst die Programme "Starte
    /// vorher" (gewartet wird im Hintergrund), dann die Verbindung. `label`: Zusatz im Tabtext.
    /// `personal`: persönliche RDP-Anzeige darüberlegen (nicht bei gewählter Gruppeneinstellung).
    pub fn launch(&mut self, c: Connection, cred: Option<Credential>, label: Option<String>, personal: bool) {
        self.tree_focus = false;
        let spec = if personal { self.build_spec(&c, cred.as_ref()) } else { self.build_spec_as_chosen(&c, cred.as_ref()) };
        // Die Verbindung kommt aus der gemeinsamen Datenbank: was sie auf diesem PC zusätzlich startet oder schreibt, bestätigt jeder
        // einmal, bei einer externen Anwendung für diesen PC, sonst je Programmlauf
        use crate::session::Consent;
        if let Some(cmd) = crate::session::needs_consent(&spec).filter(|cmd| !self.allowed_cmds.contains(cmd) && !self.db_reg.allowed_programs.contains(&cmd.id())) {
            let title = t("Programm starten", "Start program");
            let text = match &cmd {
                Consent::Proxy(s) => tf(
                    "Die Befehlszeile von \"{}\" startet auf diesem PC zusätzlich ein Programm:\n\n{}\n\nNur zulassen, wenn du es kennst. Verbinden?",
                    "The command line of \"{}\" also starts a program on this PC:\n\n{}\n\nOnly allow it if you know it. Connect?",
                    &[&c.name, s],
                ),
                Consent::Log(s) => tf(
                    "\"{}\" schreibt das Protokoll der Sitzung in eine Datei, die keine Textdatei ist:\n\n{}\n\nNur zulassen, wenn du sie kennst. Verbinden?",
                    "\"{}\" writes the log of the session to a file that is not a text file:\n\n{}\n\nOnly allow it if you know it. Connect?",
                    &[&c.name, s],
                ),
                Consent::Program(s) => tf(
                    "\"{}\" startet auf diesem PC ein Programm:\n\n{}\n\nNur zulassen, wenn du es kennst. Gefragt wird auf diesem PC nur einmal, solange sich nichts daran ändert. Starten?",
                    "\"{}\" starts a program on this PC:\n\n{}\n\nOnly allow it if you know it. You are asked only once on this PC, as long as nothing about it changes. Start?",
                    &[&c.name, s],
                ),
            };
            // Automatisches Reconnect fragte sonst alle paar Sekunden neu
            self.reconnect_ids.retain(|r| !same_id(r, &c.id));
            self.ask(title, &text, Box::new(move |app: &mut App| {
                if matches!(cmd, Consent::Program(_)) {
                    app.db_reg.allowed_programs.insert(cmd.id());
                    app.save_reg();
                }
                app.allowed_cmds.insert(cmd);
                app.launch(c, cred, label, personal);
            }));
            return;
        }
        let apps = self.effective_apps(&c, true);
        let run = self.allowed_apps(apps, &spec);
        if !run.iter().any(|a| a.wait_for_exit) {
            for a in &run {
                let _ = crate::extapps::run(a, &spec, true);
            }
            return self.start_session(&c, cred, label, spec);
        }
        self.launching.push(c.id.clone());
        let names: Vec<&str> = run.iter().filter(|a| a.wait_for_exit).map(|a| a.name.as_str()).collect();
        self.log("Info", &format!("{}: {}", c.name, tf("wartet auf {}", "waiting for {}", &[&names.join(", ")])), "Remoteject.Connect");
        let sp = spec.clone();
        self.in_background(
            move || {
                for a in &run {
                    let _ = crate::extapps::run(a, &sp, true);
                }
            },
            move |app, _| {
                if let Some(i) = app.launching.iter().position(|x| same_id(x, &c.id)) {
                    app.launching.remove(i);
                }
                app.start_session(&c, cred, label, spec);
            },
        );
    }

    fn start_session(&mut self, c: &Connection, cred: Option<Credential>, label: Option<String>, spec: LaunchSpec) {
        // Neu verbunden wird mit der gespeicherten Anmeldung, nicht mit der einmal gewählten
        let reconnect = label.is_none() && self.reconnect_ids.iter().any(|r| same_id(r, &c.id));
        match self.sessions.start(spec, reconnect) {
            Ok(id) => {
                self.tabs.push(Tab::Session { id });
                self.active_tab = self.tabs.len() - 1;
                let title = match label {
                    Some(l) => format!("{} ({l})", c.name),
                    None => self.tab_title(c),
                };
                if let Some(s) = self.sessions.get_mut(id) {
                    s.title = title;
                }
                let after = self.effective_apps(c, false);
                if !after.is_empty() {
                    self.after_apps.insert(id, after);
                }
                self.log("Info", &format!("{} -> {}", t("Verbindung wird aufgebaut", "Connecting"), c.name), "Remoteject.Connect");
                // Die gespeicherte Fassung, `c` kann für diese Sitzung andere Einstellungen tragen
                if let Some(mut c2) = self.conn(&c.id).cloned() {
                    c2.last_connection = Some(crate::db::now_stamp());
                    if let Some(cr) = cred.or_else(|| self.effective_credential(c)) {
                        c2.last_user = cr.username.clone();
                    }
                    self.save_conn(c2);
                }
            }
            Err(e) => {
                self.log("Error", &format!("{} -> {}: {}", t("Verbindung fehlgeschlagen", "Connection failed"), c.name, e), "Remoteject.Connect");
                self.error(t("Verbindungsfehler", "Connection error"), &e);
            }
        }
    }

    /// Ohne die Programme, die das Kennwort bräuchten (`%password%`) und deshalb für Leser nicht
    /// starten; das meldet sich, die Verbindung startet trotzdem.
    fn allowed_apps(&mut self, apps: Vec<ExtApp>, spec: &LaunchSpec) -> Vec<ExtApp> {
        let (refused, run): (Vec<_>, Vec<_>) = apps.into_iter().partition(|a| !spec.may_reveal && crate::extapps::uses_password(a));
        if !refused.is_empty() {
            let texts: Vec<String> = refused.iter().map(|a| crate::extapps::refused_text(&a.name)).collect();
            self.log("Warning", &texts.join(" "), "Remoteject.Connect");
            self.error(t("Externe Anwendung", "External application"), &texts.join("\n"));
        }
        run
    }

    pub fn disconnect(&mut self, conn_id: &str) {
        for id in self.sessions.for_connection(conn_id) {
            #[cfg(windows)]
            if self.asks_unfinished(id) {
                continue;
            }
            if !self.logoff_instead(id) {
                self.sessions.close(id);
            }
        }
    }

    /// Trennen und neu verbinden, sobald die bisherige Sitzung wirklich zu Ende ist (`tick_restart`).
    pub fn reconnect(&mut self, conn_id: &str) {
        #[cfg(windows)]
        if self.sessions.for_connection(conn_id).into_iter().any(|id| self.asks_unfinished(id)) {
            return;
        }
        // Beendete Sitzungen mit stehengebliebenem Tab (Terminal mit Meldung) macht der neue überflüssig
        let ended: Vec<u64> = self.sessions.list.iter().filter(|s| same_id(&s.spec.conn_id, conn_id) && s.state == SessState::Closed).map(|s| s.id).collect();
        for id in self.sessions.for_connection(conn_id) {
            self.sessions.close(id);
        }
        for id in ended {
            if let Some(i) = self.session_tab(id) {
                self.remove_tab(i);
            }
            self.sessions.remove(id);
        }
        self.restart.retain(|(r, _)| !same_id(r, conn_id));
        self.restart.push((conn_id.to_string(), Instant::now()));
    }

    fn tick_restart(&mut self) {
        for (id, since) in std::mem::take(&mut self.restart) {
            if self.sessions.for_connection(&id).is_empty() {
                self.connect(&id, None);
            } else if since.elapsed() < RESTART_WAIT {
                self.restart.push((id, since));
            } else {
                let name = self.conn(&id).map(|c| c.name.clone()).unwrap_or_default();
                self.error(&name, t("Die bisherige Sitzung beendet sich nicht. Bitte ihren Tab schließen und dann neu verbinden.", "The previous session does not end. Please close its tab and then reconnect."));
            }
        }
    }

    /// "Abmelden" im Baum: der Benutzer der offenen Sitzung, sonst der gespeicherte.
    pub fn logoff_conn(&mut self, conn_id: &str) {
        let open = self.sessions.for_connection(conn_id).into_iter().filter_map(|id| self.sessions.get(id)).find(|s| s.spec.protocol == Protocol::Rdp).map(|s| s.spec.clone());
        let Some(spec) = open.or_else(|| self.conn(conn_id).map(|c| self.build_spec(c, None))) else { return };
        self.logoff_on_server(&spec, |app, e| app.error(t("Abmelden", "Log off"), &e));
    }

    /// Benutzer von `spec` auf dem Server abmelden, im Hintergrund: ein Server, der nicht antwortet,
    /// hielte sonst das Fenster an. Mit den Zugangsdaten der Verbindung, nicht mit dem eigenen
    /// Windows-Konto: das hat auf dem Server meist keine Rechte zum Abmelden (Zugriff verweigert).
    fn logoff_on_server(&mut self, spec: &LaunchSpec, failed: impl FnOnce(&mut App, String) + 'static) {
        let cred = crate::wts::WtsCred { user: spec.username.clone(), domain: spec.domain.clone(), password: spec.password.clone() };
        let (server, user, name) = (crate::target::host_of(&spec.host), spec.username.clone(), spec.name.clone());
        self.in_background(
            move || crate::wts::as_user(Some(&cred), || crate::wts::logoff_user(&server, &user)),
            move |app, r| match r {
                Ok(_) => app.log("Info", &format!("{} -> {name}", t("Abgemeldet", "Logged off")), "Remoteject.Session.Logoff"),
                Err(e) => {
                    app.log("Error", &format!("{name}: {e}"), "Remoteject.Session.Logoff");
                    failed(app, e);
                }
            },
        );
    }

    /// Tab von `from` nach `to` verschieben (Ziehen in der Tab-Leiste). Der aktive Tab bleibt aktiv,
    /// wo immer er danach steht.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        let a = self.active_tab;
        self.active_tab = if a == from {
            to
        } else if from < a && a <= to {
            a - 1
        } else if to <= a && a < from {
            a + 1
        } else {
            a
        };
    }

    /// Icon-ID einer Verbindung wie im Baum; ohne Verbindung (Quick Connect) oder ohne eigenes
    /// Icon das des Protokolls.
    pub fn conn_icon(&self, conn_id: &str, protocol: Protocol) -> String {
        self.conns
            .iter()
            .find(|c| !conn_id.is_empty() && c.id == conn_id)
            .map(|c| c.icon.clone())
            .filter(|i| !i.is_empty())
            .unwrap_or_else(|| crate::icons::icon_for_protocol(protocol).to_string())
    }

    /// Offene Sitzung der Verbindung zeigen: ihren Tab aktivieren und ein eigenes Fenster (gelöst
    /// oder mstsc) nach vorn holen. `false`, wenn die Verbindung nicht offen ist.
    pub fn show_connection(&mut self, conn_id: &str) -> bool {
        let existing = self.sessions.for_connection(conn_id);
        let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Session { id } if existing.contains(id))) else {
            return false;
        };
        self.active_tab = i;
        if let Some(Tab::Session { id }) = self.tabs.get(i) {
            // Im Tab eingebettet tut das nichts; gelöst oder in mstsc kommt das Fenster nach vorn
            self.sessions.bring_to_front(*id);
        }
        true
    }

    pub fn is_connected(&self, conn_id: &str) -> bool {
        !self.sessions.for_connection(conn_id).is_empty()
    }

    /// Quick Connect: Ziel aus dem Feld mit dem in den Optionen gewählten Protokoll öffnen.
    pub fn quick_connect(&mut self) {
        let target = self.quick.trim().to_string();
        if target.is_empty() {
            return;
        }
        let proto = Protocol::from_guid(&self.cfg_str("QuickConnectType"))
            .or_else(|| Protocol::from_guid(&self.cfg_str("DefaultProtocol")))
            .unwrap_or(Protocol::Rdp);
        let mut c = Connection::new(ROOT_FOLDER, proto);
        c.id = format!("QC-{}", new_id());
        c.name = format!("{}{}", self.cfg_str("QuickConnectLabel"), target);
        c.target = target.clone();
        let sid = self.cfg_str("QuickConnectSettings");
        if self.profile(&sid).is_some() {
            c.setting = Some(sid);
        }
        let cid = self.cfg_str("QuickConnectCredentials");
        if self.cred(&cid).is_some() {
            c.credential = Some(cid);
        }
        // Verlauf
        crate::dialogs::quick_connect::add_history(self, &target);
        let spec = self.build_spec(&c, None);
        match self.sessions.start(spec, false) {
            Ok(id) => {
                if let Some(s) = self.sessions.get_mut(id) {
                    s.title = c.name.clone();
                }
                self.tabs.push(Tab::Session { id });
                self.active_tab = self.tabs.len() - 1;
                self.log("Info", &format!("Quick Connect -> {}", c.target), "Remoteject.QuickConnect");
            }
            Err(e) => self.error("Quick Connect", &e),
        }
    }

    /// Eingebettete Sitzungen ganz ausblenden? Nur gesperrt: dann soll niemand sehen, was darin
    /// läuft. Ein Sitzungsfenster liegt über allem, was egui zeichnet; Dialoge, Menüs,
    /// Kontextmenüs, der aufgeklappte Baum und Tooltips schneiden deshalb ihre Fläche aus
    /// (`session_cutouts`), die Sitzung bleibt drumherum sichtbar.
    pub fn sessions_blocked(&self) -> bool {
        self.locked
    }

    /// Ein Dialog ist offen: die Sitzung bleibt sichtbar, nimmt aber keine Eingaben an, bis er zu ist.
    pub fn session_input_locked(&self) -> bool {
        self.dialogs.iter().any(|d| d.blocks_sessions())
    }

    /// Flächen (in Punkten) aller sichtbaren Dialoge, Menüs, Kontextmenüs, des aufgeklappten Baums
    /// und von Tooltips (egui-Ebenen `Middle`, `Foreground` und `Tooltip`), etwas größer für den
    /// Rand. Dort wird das Sitzungsfenster im Tab ausgeschnitten.
    pub fn session_cutouts(&self) -> Vec<egui::Rect> {
        self.overlay_rects(&[egui::Order::Middle, egui::Order::Foreground, egui::Order::Tooltip])
    }

    /// Liegt ein bedienbares Overlay (Menü, aufgeklappter Baum) über der Sitzung im Tab? Dann hält
    /// das Hauptfenster die Maus wie ein Windows-Menü: ein Klick auf die Sitzung schließt das Menü,
    /// statt in die Sitzung zu gehen.
    pub fn menu_over_session(&self) -> bool {
        let Some(tab) = self.tab_rect else { return false };
        self.overlay_rects(&[egui::Order::Foreground]).iter().any(|r| r.intersects(tab))
    }

    fn overlay_rects(&self, orders: &[egui::Order]) -> Vec<egui::Rect> {
        self.ctx.memory(|m| {
            let mut v: Vec<egui::Rect> = m
                .areas()
                .visible_layer_ids()
                .into_iter()
                .filter(|l| orders.contains(&l.order))
                .filter_map(|l| m.area_rect(l.id))
                .filter(|r| r.is_positive())
                .map(|r| r.expand(2.0))
                .collect();
            // feste Reihenfolge: sonst wechselt die Menge je Bild und die Region würde neu gesetzt
            v.sort_by(|a, b| (a.min.x, a.min.y, a.max.x, a.max.y).partial_cmp(&(b.min.x, b.min.y, b.max.x, b.max.y)).unwrap_or(std::cmp::Ordering::Equal));
            v
        })
    }

    /// Sitzungen verwalten: Einbettung, Ende, Reconnect. Einmal je Frame.
    pub fn tick_sessions(&mut self) {
        let ppp = self.ctx.pixels_per_point();
        let rect = self.tab_rect.map(|r| ((r.left() * ppp).round() as i32, (r.top() * ppp).round() as i32, (r.width() * ppp).round() as i32, (r.height() * ppp).round() as i32));
        let blocked = self.sessions_blocked();
        let visible = self.active_session();
        let px = |r: egui::Rect| ((r.left() * ppp).floor() as i32, (r.top() * ppp).floor() as i32, (r.width() * ppp).ceil() as i32, (r.height() * ppp).ceil() as i32);
        let cutouts = self.session_cutouts();
        let covered = self.tab_rect.is_some_and(|tab| cutouts.iter().any(|r| r.intersects(tab)));
        self.sessions.set_cutouts(cutouts.into_iter().map(px).collect());
        self.sessions.set_input_locked(self.session_input_locked());
        let hold = !blocked && visible.is_some() && self.menu_over_session();
        if hold != self.mouse_held {
            self.mouse_held = hold;
            match (hold, self.host_hwnd) {
                (true, Some(h)) => crate::winutil::hold_mouse(h),
                (false, _) => crate::winutil::release_mouse(),
                _ => {}
            }
        }
        #[cfg(windows)]
        for x in self.sessions.list.iter_mut().filter_map(|s| s.transfer.as_mut()).filter(|x| !x.prepared) {
            x.prepare(self.db_reg.tls_hosts.get(&x.host_id()).cloned(), self.db_reg.transfer_dir.as_deref());
        }
        let events = self.sessions.tick(self.host_hwnd, rect, visible, blocked, self.locked);
        self.tick_shot(covered);
        #[cfg(windows)]
        crate::web::detect_tick(self.host_hwnd);
        for e in events {
            match e {
                SessEvent::Connected(id) => {
                    let name = self.sessions.get(id).map(|s| s.spec.name.clone()).unwrap_or_default();
                    // Reconnect ist einmalig: beim ersten Verbinden fällt die Verbindung aus der Liste
                    if let Some(conn_id) = self.sessions.get(id).map(|s| s.spec.conn_id.clone()) {
                        self.reconnect_ids.retain(|r| !same_id(r, &conn_id));
                    }
                    // Eingebautes Terminal: dazu Benutzer und Server, der Benutzer kann aus "Anmelden als" stammen
                    #[cfg(windows)]
                    let name = match self.sessions.get(id).and_then(|s| s.term.as_ref()) {
                        Some(tt) if !tt.user().is_empty() => format!("{name} ({}@{})", tt.user(), tt.host()),
                        Some(tt) => format!("{name} ({})", tt.host()),
                        None => name,
                    };
                    self.log("Info", &format!("{} -> {}", t("Verbunden", "Connected"), name), "Remoteject.Session.ClientConnected");
                }
                SessEvent::Closed { id, conn_id, seconds, user_closed } => {
                    let (name, spec) = match self.sessions.get(id) {
                        Some(s) => (s.spec.name.clone(), Some(s.spec.clone())),
                        None => (String::new(), None),
                    };
                    // Dateitransfer: beim nächsten Mal links wieder in diesem Ordner
                    #[cfg(windows)]
                    if self.keep_transfer_dir(id) {
                        self.save_reg();
                    }
                    // Nach einer Absage des Servers (RDP, eingebautes VNC) oder wenn der Benutzer den
                    // Versuch abbricht (auch in einer Rückfrage) nicht von selbst wieder anfangen.
                    // Stand die Sitzung, gilt ein inzwischen eingeschaltetes Reconnect.
                    let vnc = spec.as_ref().is_some_and(|s| matches!(&s.settings, ProtoSettings::Vnc(v) if v.builtin));
                    let gave_up = self.sessions.get(id).is_some_and(|s| s.no_retry || (user_closed && (vnc || s.connected_at.is_none())));
                    if gave_up {
                        self.reconnect_ids.retain(|r| !same_id(r, &conn_id));
                    }
                    self.log("Info", &format!("{} -> {}", t("Getrennt", "Disconnected"), name), "Remoteject.Session.ClientDisconnected");
                    let after = self.after_apps.remove(&id);
                    let conn = self.conn(&conn_id).cloned();
                    // Verbindung nicht mehr da (andere Datenbank offen): die Programme vom Start
                    let apps = conn.as_ref().map(|c| self.effective_apps(c, false)).or(after).unwrap_or_default();
                    if let Some(sp) = &spec {
                        for a in self.allowed_apps(apps, sp) {
                            let _ = crate::extapps::run(&a, sp, false);
                        }
                    }
                    if let Some(mut c) = conn {
                        c.last_con_time = seconds;
                        c.con_time += seconds;
                        self.save_conn(c);
                    }
                    // Eingebautes Terminal mit Fehler: der Tab bleibt mit Meldung und "Neu verbinden"
                    if self.sessions.get(id).is_some_and(|s| s.keeps_tab()) {
                        continue;
                    }
                    // Tab schließen
                    if let Some(i) = self.session_tab(id) {
                        self.remove_tab(i);
                    }
                    self.sessions.remove(id);
                }
                SessEvent::Notice(id, text) => {
                    let name = self.sessions.get(id).map(|s| s.spec.name.clone()).unwrap_or_default();
                    self.log("Warning", &format!("{name}: {text}"), "Remoteject.Session.Terminal");
                }
                SessEvent::Status(id, warn, text) => {
                    let name = self.sessions.get(id).map(|s| s.spec.name.clone()).unwrap_or_default();
                    self.set_status(if warn { "Warning" } else { "Info" }, &format!("{name}: {text}"));
                }
                SessEvent::Error(id, e) => {
                    let name = self.sessions.get(id).map(|s| s.spec.name.clone()).unwrap_or_default();
                    self.log("Error", &format!("{name}: {e}"), "Remoteject.Session.Error");
                    // RDP und eingebautes VNC: Grund der Trennung sonst nirgends sichtbar. Ein
                    // automatischer Versuch, neu zu verbinden, bleibt still im Logbuch, solange er
                    // weiterläuft, sonst käme alle paar Sekunden ein Dialog dazu
                    let show = self.sessions.get(id).is_some_and(|s| match &s.spec.settings {
                        ProtoSettings::Vnc(v) => v.builtin && (!s.reconnect || s.no_retry || s.connected_at.is_some()),
                        // Ein automatischer Versuch meldet nur das Ende einer Sitzung, die stand
                        _ => s.spec.protocol == Protocol::Rdp && (!s.reconnect || s.no_retry || s.connected_at.is_some()),
                    });
                    if show {
                        self.error(&name, &e);
                    }
                }
                SessEvent::Redocked { id, from_window } => {
                    // zurückgeholte Sitzung: ihr Tab wird aktiv, Tasten gehen in die Sitzung
                    if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Session { id: x } if *x == id)) {
                        self.active_tab = i;
                        self.sessions.request_focus(id);
                        self.tree_focus = false;
                    }
                    // aus dem Systemmenü des Fensters: das Hauptfenster kann minimiert, versteckt
                    // oder verdeckt sein, die Sitzung erschiene dann nirgends
                    if from_window {
                        self.raise_main();
                    }
                }
            }
        }
        if !self.locked {
            self.tick_restart();
        }
        // Fingerabdruck oder Anmeldung, auf die eine VNC-Sitzung wartet
        #[cfg(windows)]
        crate::dialogs::vnc::ask_pending(self);
        // Benutzer oder Frage von ssh, worauf ein Terminal wartet
        #[cfg(windows)]
        crate::dialogs::term::ask_pending(self);
        // Anmeldung, Schlüssel oder vorhandene Datei, worauf ein Dateitransfer wartet
        #[cfg(windows)]
        crate::dialogs::transfer::ask_pending(self);
        if crate::tabs::keyseq::ABORTED.swap(false, std::sync::atomic::Ordering::Relaxed) {
            self.set_status("Warning", t("Tastenfolge abgebrochen: das Fenster der Sitzung war nicht mehr vorn.", "Key sequence stopped: the window of the session was no longer in front."));
        }
        // Popups aus Web-Tabs, die einen neuen Tab wollen
        #[cfg(windows)]
        {
            let pops: Vec<(String, bool)> = crate::web::POPUPS.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default();
            for (url, bar) in pops.into_iter().filter(|(url, _)| crate::session::is_web_url(url)) {
                let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
                c.id = format!("WEB-{}", new_id());
                c.name = url.clone();
                c.target = url;
                let mut spec = self.popup_spec(&c);
                if let ProtoSettings::Web(w) = &mut spec.settings {
                    w.address_bar = bar;
                }
                if let Ok(id) = self.sessions.start(spec, false) {
                    self.tabs.push(Tab::Session { id });
                    self.active_tab = self.tabs.len() - 1;
                }
            }
        }
    }

    pub fn toggle_reconnect(&mut self, conn_id: &str, on: bool) {
        self.reconnect_ids.retain(|r| !same_id(r, conn_id));
        if on {
            self.reconnect_ids.push(conn_id.to_string());
        }
        for id in self.sessions.for_connection(conn_id) {
            if let Some(s) = self.sessions.get_mut(id) {
                s.reconnect = on;
            }
        }
        self.last_reconnect_tick = Instant::now();
    }

    /// Alle Verbindungen anpingen (Verbindungscheck); Ergebnisse kommen asynchron.
    pub fn start_ping_all(&mut self) {
        let targets: Vec<(String, String)> = self.conns.iter().filter(|c| !c.deleted && c.protocol != Protocol::ExtApp).map(|c| (c.id.clone(), c.target.clone())).collect();
        let ipv4 = self.cfg_bool("PingIpv4");
        let (tx, rx) = std::sync::mpsc::channel();
        self.ping_rx = Some(rx);
        self.ping_results.clear();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let chunks: Vec<Vec<(String, String)>> = targets.chunks(16).map(|c| c.to_vec()).collect();
            for chunk in chunks {
                let handles: Vec<_> = chunk
                    .into_iter()
                    .map(|(id, host)| {
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            let r = crate::winutil::ping(&crate::target::host_of(&host), 1000, ipv4);
                            let _ = tx.send((id, r));
                        })
                    })
                    .collect();
                for h in handles {
                    let _ = h.join();
                }
                ctx.request_repaint();
            }
        });
    }

    pub fn poll_pings(&mut self) {
        if let Some(rx) = &self.ping_rx {
            loop {
                match rx.try_recv() {
                    Ok((id, r)) => {
                        self.ping_results.insert(id, r);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    // Alle fertig: Knopf und Anzeige wieder frei
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.ping_rx = None;
                        break;
                    }
                }
            }
        }
    }

    /// Bild des aktiven Sitzungstabs speichern (Toolbar "Screenshot").
    pub fn take_session_screenshot(&mut self) {
        self.request_shot(ShotKind::Save);
    }

    /// Aufnehmen, sobald nichts mehr über der Sitzung liegt (Menü des Pfeils, Ausschnitt) und das Loch
    /// im Sitzungsfenster wieder gefüllt ist (`tick_sessions`), sonst fehlte dort das Bild.
    pub fn request_shot(&mut self, kind: ShotKind) {
        let Some(id) = self.active_session() else {
            return self.info(t("Screenshot", "Screenshot"), t("Kein Verbindungstab aktiv.", "No connection tab is active."));
        };
        self.dialogs.retain(|d| !d.is_snip());
        self.shot_due = Some(ShotDue { id, kind, asked: Instant::now(), clear: None });
        self.ctx.request_repaint();
    }

    /// Einmal je Bild, nachdem die Sitzungsfenster ihre Ausschnitte haben.
    fn tick_shot(&mut self, covered: bool) {
        let Some(d) = &mut self.shot_due else { return };
        if self.locked {
            self.shot_due = None;
            return;
        }
        // Eine Sitzung im eigenen Fenster deckt hier nichts zu
        let covered = covered && !self.sessions.is_detached(d.id);
        if covered {
            d.clear = None;
        } else if d.clear.is_none() {
            d.clear = Some(Instant::now());
        }
        // Kurz warten, bis das Fenster sich neu gezeichnet hat
        let ready = d.clear.is_some_and(|c| c.elapsed() >= std::time::Duration::from_millis(80));
        let (id, kind, late) = (d.id, d.kind, d.asked.elapsed() >= std::time::Duration::from_secs(2));
        if !ready && late {
            self.shot_due = None;
            return self.error(t("Screenshot", "Screenshot"), t("Über der Sitzung liegt noch ein anderes Fenster. Bitte erst schließen.", "Another window still covers the session. Please close it first."));
        }
        if !ready {
            self.ctx.request_repaint_after(std::time::Duration::from_millis(20));
            return;
        }
        self.shot_due = None;
        if self.active_session() == Some(id) {
            self.shoot(id, kind);
        }
    }

    fn shoot(&mut self, id: u64, kind: ShotKind) {
        let name = self.sessions.get(id).map(|s| s.spec.name.clone()).unwrap_or_default();
        let Some((w, h, px)) = self.sessions.capture_shown(id) else {
            self.error(t("Screenshot", "Screenshot"), t("Das Fenster konnte nicht aufgenommen werden.", "The window could not be captured."));
            return;
        };
        let shot = crate::dialogs::snip::Shot { w, h, px };
        match kind {
            ShotKind::Save => drop(self.save_shot(&name, &shot)),
            ShotKind::Copy => drop(self.copy_shot(&shot)),
            ShotKind::Snip => crate::dialogs::snip::open(self, id, name, shot),
        }
    }

    /// Als PNG in den eingestellten Ordner; überschreibt nie ein vorhandenes Bild.
    pub fn save_shot(&mut self, name: &str, shot: &crate::dialogs::snip::Shot) -> bool {
        let dir = self.cfg_str("ScreenshotPath");
        let file = crate::defaults::screenshot_name(&self.cfg_str("ScreenshotName"), name);
        let _ = std::fs::create_dir_all(&dir);
        let path = crate::defaults::free_path(std::path::Path::new(&dir), &file, "png");
        let r = image::save_buffer(&path, &shot.px, shot.w, shot.h, image::ColorType::Rgba8);
        match &r {
            Ok(()) => self.log("Info", &format!("Screenshot -> {}", path.display()), "Remoteject.Screenshot"),
            Err(e) => self.error(t("Screenshot", "Screenshot"), &e.to_string()),
        }
        r.is_ok()
    }

    pub fn copy_shot(&mut self, shot: &crate::dialogs::snip::Shot) -> bool {
        let ok = crate::winutil::clipboard_write_image(shot.w, shot.h, &shot.px);
        if ok {
            self.set_status("Info", &tf("Screenshot in der Zwischenablage, {} x {} Pixel", "Screenshot in the clipboard, {} x {} pixels", &[&shot.w.to_string(), &shot.h.to_string()]));
        } else {
            self.error(t("Screenshot", "Screenshot"), t("Die Zwischenablage ist gerade belegt. Bitte noch einmal versuchen.", "The clipboard is busy. Please try again."));
        }
        ok
    }

    /// Datenbank bereit für Menüs und Werkzeugleiste: keine Anmeldung offen (beim Start ist `db`
    /// dann nur Platzhalter, beim Umschalten noch die alte Datenbank) und nicht gesperrt. Auf dem
    /// Sperrbildschirm bleiben nur Datei > Beenden und Hilfe, sonst ginge etwa Wiederherstellen
    /// ohne Kennwort. Ohne geöffnete Datenbank (nur Platzhalter) ebenfalls nicht bereit.
    pub fn db_ready(&self) -> bool {
        self.login.is_none() && !self.locked && !self.placeholder
    }

    /// Datenbanken anlegen, öffnen und wechseln: bereit oder keine Datenbank geöffnet.
    pub fn can_open_db(&self) -> bool {
        self.login.is_none() && !self.locked
    }

    /// Sperren (von Hand, nach Leerlauf, Sprungliste). Offene Dialoge, Rückfragen und Rückrufe
    /// gehen zu, sonst ließen sie sich am Sperrbildschirm vorbei weiter benutzen. Eine laufende
    /// Anmeldung an einer anderen Datenbank bricht ab, gesperrt wird die offene. Die Sperre steht
    /// sofort in `databases.json` und gilt so auch nach einem Absturz. Ohne offene Datenbank
    /// (auch auf dem Anmeldebildschirm beim Start) gibt es nichts zu sperren; angemeldete
    /// geparkte Datenbanken werden dann abgemeldet.
    pub fn lock(&mut self) {
        if self.placeholder {
            self.drop_parked();
            return;
        }
        self.login = None;
        self.login_pending = None;
        self.lock_epoch += 1;
        for t in &mut self.tabs {
            if let Tab::View(v) = t {
                v.on_lock();
            }
        }
        self.dialogs.clear();
        self.new_dialogs.clear();
        self.after.clear();
        self.saves_locked();
        self.show_lock_screen();
    }

    /// Sperrbildschirm über einer offenen Datenbank (nicht die Anmeldung).
    pub fn lock_screen_shown(&self) -> bool {
        self.locked && self.login.is_none() && !self.placeholder
    }

    /// Sperrbildschirm der aktiven Datenbank zeigen und die Sperre speichern. Die Schlüsseldatei
    /// kommt vorbelegt aus der Liste. Steht schon eine andere als gesperrt in der Liste (nach einem
    /// Neustart hier angemeldet), bleibt sie es: ihre Sperre hebt nur sie selbst auf.
    /// Ist die Datenbank gemerkt, geht ihr Schlüssel bis zum Entsperren aus `remember.json` (die
    /// Liste behält `remembered_id`): so öffnet sie nach einem Neustart auch dann nicht ohne
    /// Kennwort, wenn jemand `locked` aus `databases.json` löscht.
    fn show_lock_screen(&mut self) {
        self.locked = true;
        self.lock_input.clear();
        self.lock_error = None;
        self.lock_keyfile = self.db_reg.list.get(self.db_reg.active).map(|e| e.keyfile.clone()).unwrap_or_default();
        if self.db_reg.locked.is_none() {
            self.db_reg.locked = self.db.file().map(|f| crate::dbreg::Locked { db_id: f.db_id(), path: self.db_reg.list.get(self.db_reg.active).map(|e| e.path.clone()).unwrap_or_default() });
        }
        if let Some((id, user)) = self.remembered_active() {
            if let Err(e) = self.write_key(&id, &user, None) {
                eprintln!("remember.json: {e}");
                self.log(
                    "Warning",
                    &format!("{}\n{e}", t("remember.json lässt sich nicht schreiben, der gemerkte Schlüssel bleibt dort stehen.", "remember.json cannot be written, the remembered key stays in it.")),
                    "Remoteject.Database.Lock",
                );
            }
        }
        self.save_reg();
    }

    /// Kennung und Konto der aktiven Datenbank, wenn die Liste sie als gemerkt führt
    /// (`remembered_id` gleich ihrer Kennung).
    fn remembered_active(&self) -> Option<(String, String)> {
        let id = self.db.file()?.db_id();
        let e = self.db_reg.list.get(self.db_reg.active)?;
        (e.remembered_id.as_deref() == Some(id.as_str())).then(|| (id, e.user.trim().to_string()))
    }

    /// Sperrbildschirm über offenen Daten: kein Wechsel, kein Anlegen, kein Entfernen. Sonst ist
    /// alles erlaubt; solange `db_reg.locked` steht, öffnet nur keine Datenbank mit dem gemerkten
    /// Schlüssel (`open_remembered`).
    fn refuse_while_locked(&self) -> Result<(), String> {
        if self.lock_screen_shown() {
            return Err(t("Das Programm ist gesperrt. Bitte zuerst entsperren.", "The program is locked. Please unlock it first.").into());
        }
        Ok(())
    }

    /// Dialoge zeichnen, danach die Rückrufe ausführen. Wechselt dabei die Datenbank oder wird
    /// gesperrt, gehen die übrigen Dialoge und Rückrufe verloren statt weiter zu wirken.
    /// Ändert er sich (Sperre, Datenbankwechsel), sind alle offenen Dialoge weg.
    pub fn dialog_stand(&self) -> (u64, u64) {
        (self.db_switches, self.lock_epoch)
    }

    pub fn run_dialogs(&mut self, ctx: &egui::Context) {
        let stand = self.dialog_stand();
        let mut dialogs = std::mem::take(&mut self.dialogs);
        let had_dialogs = !dialogs.is_empty();
        dialogs.retain_mut(|d| (self.db_switches, self.lock_epoch) == stand && d.show(ctx, self));
        if (self.db_switches, self.lock_epoch) != stand {
            dialogs.clear();
        }
        if dialogs.iter().any(|d| d.modal()) {
            crate::ui_util::block_behind(ctx);
        }
        dialogs.append(&mut self.new_dialogs);
        self.dialogs = dialogs;
        if had_dialogs && self.dialogs.is_empty() {
            self.return_focus(ctx);
        }
        let stand = (self.db_switches, self.lock_epoch);
        for cb in std::mem::take(&mut self.after) {
            if (self.db_switches, self.lock_epoch) != stand {
                break;
            }
            cb(self);
        }
    }

    /// Der letzte Dialog ist zu: der Fokus geht an den Baum zurück, außer ein Bedienelement des
    /// Hauptfensters (etwa das Suchfeld) hat ihn oder eine Sitzung ist der aktive Tab. Ein Feld
    /// des geschlossenen Dialogs gibt ihn ab.
    fn return_focus(&mut self, ctx: &egui::Context) {
        if let Some(id) = ctx.memory(|m| m.focused()) {
            if ctx.read_response(id).is_some_and(|r| r.layer_id.order == egui::Order::Background) {
                return;
            }
            ctx.memory_mut(|m| m.surrender_focus(id));
        }
        if !matches!(self.tabs.get(self.active_tab), Some(Tab::Session { .. })) {
            self.tree_focus = true;
        }
    }

    /// Sperrbildschirm: Kennwort und, falls das Konto eine braucht, Schlüsseldatei aus den Feldern
    /// prüfen. Fehlt die Schlüsseldatei, sagt die Meldung das statt "Kennwort falsch", und das
    /// Kennwort bleibt stehen; mit Schlüsseldatei kann beides falsch sein. Passt eine andere als
    /// die aus der Liste, merkt sich die Liste deren Pfad.
    pub fn unlock_submit(&mut self) {
        let uses_keyfile = self.db.file().is_some_and(|f| f.me().uses_keyfile);
        let path = self.lock_keyfile.trim().to_string();
        let keyfile = if uses_keyfile && !path.is_empty() {
            match crate::dbfile::file::keyfile_hash(std::path::Path::new(&path)) {
                Ok(h) => Some(h),
                Err(_) => {
                    self.lock_error = Some(format!("{} {path}", t("Die Schlüsseldatei wurde nicht gefunden:", "The key file was not found:")));
                    return;
                }
            }
        } else {
            None
        };
        let password = std::mem::take(&mut self.lock_input);
        if !self.unlock(&crate::dbfile::file::Login { password, keyfile, ..Default::default() }) {
            self.lock_error = Some(if !uses_keyfile {
                t("Kennwort falsch.", "Wrong password.").to_string()
            } else if path.is_empty() {
                t("Bitte zusätzlich die Schlüsseldatei angeben.", "Please also select the key file.").to_string()
            } else {
                t("Kennwort oder Schlüsseldatei falsch.", "Password or key file wrong.").to_string()
            });
            return;
        }
        if uses_keyfile {
            if let Some(e) = self.db_reg.list.get_mut(self.db_reg.active).filter(|e| e.keyfile != path) {
                e.keyfile = path;
                self.save_reg();
            }
        }
    }

    /// Entsperren: Kennwort (und Schlüsseldatei) des angemeldeten Kontos prüfen, auch wenn die
    /// Datenbank gemerkt ist. Erst das löscht die Sperre in `databases.json`; beim ersten Mal
    /// kommen die Daten und, nach dem Start, die Startaktionen.
    pub fn unlock(&mut self, login: &crate::dbfile::file::Login) -> bool {
        if self.login.is_some() || !self.db.file().is_some_and(|f| f.check_password(login)) {
            return false;
        }
        let first = self.folders.is_empty();
        self.locked = false;
        self.tree_focus = true;
        self.lock_input.clear();
        self.lock_error = None;
        // Nur die gesperrte Datenbank selbst hebt die Sperre auf: war beim Sperren schon eine
        // andere gesperrt (Neustart, dann hier angemeldet), bleibt deren Sperre
        let id = self.db.file().map(|f| f.db_id());
        if self.db_reg.locked.as_ref().is_some_and(|l| Some(&l.db_id) == id.as_ref()) {
            self.db_reg.locked = None;
        }
        // Beim Sperren aus `remember.json` genommen: wieder eintragen
        if let (Some((id, user)), Some(kek)) = (self.remembered_active(), self.kek.as_ref()) {
            if !crate::dbfile::remember::Remembered::load().has(&id, &user) {
                self.remember_key(&id, &user, Some(kek));
            }
        }
        self.save_reg();
        if first {
            self.reload_all();
            if !std::mem::take(&mut self.switched) {
                self.after_unlock();
            }
        }
        // Das Sperren hat einen offenen Pflichtwechsel geschlossen
        self.after_login();
        // ... und einen noch nicht bestätigten Wiederherstellungscode
        crate::dialogs::personal::reopen_pending(self);
        true
    }

    pub fn shutdown(&mut self) {
        if self.screenshot.is_none() {
            self.keep_window_place();
        }
        let open: Vec<String> = self.tabs.iter().filter_map(|t| match t {
            Tab::Session { id } => self.sessions.get(*id).filter(|s| s.state != SessState::Closed).map(|s| s.spec.conn_id.clone()),
            _ => None,
        }).collect();
        if self.screenshot.is_none() {
            // Jede offene Datenbank merkt sich nur ihre eigenen Verbindungen
            let own = |conns: &[Connection]| open.iter().filter(|id| conns.iter().any(|c| same_id(&c.id, id))).cloned().collect::<Vec<_>>().join(";");
            let here = own(&self.conns);
            for (db, _, _) in self.parked.values() {
                db.set_setting("OpenConnections", &own(&db.load_connections()));
            }
            self.set_cfg("OpenConnections", &here);
            self.set_cfg("TreeWidth", &self.tree_width_text());
            #[cfg(windows)]
            for id in self.sessions.list.iter().map(|s| s.id).collect::<Vec<_>>() {
                self.keep_transfer_dir(id);
            }
            // Layout für den nächsten Start ohne Datenbank oder mit Anmeldung
            self.remember_ui();
            self.save_reg();
        }
        // Abmelden von Windows oder "Trotzdem beenden": nicht mehr auf den Server warten
        let hard = self.db.remote().is_some() && (self.saves.quit_anyway || crate::window::session_ending());
        let clean = if hard {
            let clean = self.finish_hard();
            let buf = std::mem::take(&mut self.account_pending);
            self.keep_for_later(buf);
            clean
        } else {
            self.settle_saves();
            self.flush_account();
            self.note_unfinished();
            true
        };
        self.sessions.shutdown();
        // Beendet mit unbestätigtem Wiederherstellungscode (auch gesperrt oder beim Abmelden)
        crate::dialogs::personal::drop_pending(self);
        // Automatische Sicherung jeder offenen Datenbank, je nach deren Einstellung; nicht, wenn sie
        // etwas enthielte, das der Server nie bestätigt hat
        if self.screenshot.is_none() && clean {
            crate::backup::auto_backup(self);
        }
        self.db.checkpoint();
    }
}

pub fn base64_encode(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(b)
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s.trim()).ok()
}

/// Natürliche Sortierung (W2 vor W10), ohne Groß/Klein.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek(), bi.peek()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = ai.peek().filter(|c| c.is_ascii_digit()) {
                    na.push(*c);
                    ai.next();
                }
                let mut nb = String::new();
                while let Some(c) = bi.peek().filter(|c| c.is_ascii_digit()) {
                    nb.push(*c);
                    bi.next();
                }
                let o = na.parse::<u64>().unwrap_or(0).cmp(&nb.parse::<u64>().unwrap_or(0));
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
            (Some(x), Some(y)) => {
                let o = x.cmp(y);
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

/// Fenstertitel: "Remoteject", im Wiederherstellungsmodus mit Hinweis, optional mit aktivem Tab.
/// Ist eine Server-Datenbank nur lesend offen, steht das dahinter.
pub fn window_title(app: &App) -> String {
    let title = title_base(app);
    if !app.placeholder && app.db.remote().is_some_and(|r| r.offline()) {
        return format!("{title} {}", read_only_text());
    }
    title
}

/// Fenstertitel ohne die Markierung "nur lesend".
fn title_base(app: &App) -> String {
    if app.restore_mode {
        return format!("Remoteject - {}", t("Wiederherstellung aktiv", "Restore mode active"));
    }
    if app.cfg_bool("ShowActiveConnInTitle") {
        if let Some(Tab::Session { id }) = app.tabs.get(app.active_tab) {
            if let Some(s) = app.sessions.get(*id) {
                return format!("Remoteject - {}", s.title);
            }
        }
    }
    "Remoteject".to_string()
}

/// Zeitgesteuertes: automatischer Tabwechsel, Sperre bei Inaktivität, Fenstergröße merken.
/// ReconnectTime in Sekunden: gültig 10..100, sonst 10.
pub fn reconnect_time(app: &App) -> u64 {
    let v = app.cfg_i64("ReconnectTime", 10);
    if (10..=100).contains(&v) { v as u64 } else { 10 }
}

/// TabSwapTime in Sekunden, mindestens 10.
pub fn tab_swap_time(app: &App) -> u64 {
    app.cfg_i64("TabSwapTime", 30).max(10) as u64
}

/// Sperre nach Leerlauf eingeschaltet und etwas zu sperren (gesperrt wird auch ohne
/// App-Kennwort, LockApplication mit force). Greift auch auf dem Anmeldebildschirm einer anderen
/// Datenbank: `lock` bricht die Anmeldung ab und sperrt die offene. Ohne offene Datenbank nur,
/// solange geparkte angemeldet sind: `lock` meldet sie ab.
fn idle_lock_armed(app: &App) -> bool {
    app.cfg_bool("AutoIdleLock") && !app.lock_screen_shown() && (!app.placeholder || !app.parked.is_empty()) && app.screenshot.is_none()
}

/// Leerlauf von `idle_secs` Sekunden: über der eingestellten Zeit sperren (`true`).
fn idle_lock(app: &mut App, idle_secs: u64) -> bool {
    let limit = app.cfg_i64("AutoLockIdleTime", 1).max(1) as u64 * 60;
    if !idle_lock_armed(app) || idle_secs <= limit {
        return false;
    }
    app.lock();
    app.log("Info", t("Automatisch gesperrt", "Locked automatically"), "Remoteject.LockApplication");
    true
}

pub fn periodic(app: &mut App, ctx: &egui::Context) {
    app.poll_jobs();
    // Datei-Datenbank: was ein anderer PC gespeichert hat, nachladen (der Server meldet sich über
    // `poll_remote`)
    if !app.placeholder && !app.locked && app.db.remote().is_none() {
        if app.last_file_check.elapsed() >= FILE_CHECK {
            app.last_file_check = Instant::now();
            app.adopt_foreign();
        }
        ctx.request_repaint_after(FILE_CHECK);
    }
    // Infobereich
    if app.screenshot.is_none() {
        if let Some(h) = app.host_hwnd {
            let want = app.cfg_bool("UseTrayIcon");
            if want && !crate::tray::running() {
                crate::tray::start(h);
            } else if !want && crate::tray::running() {
                crate::tray::stop();
            }
            if want && app.cfg_bool("MinimizeToTray") {
                crate::tray::hide_if_minimized();
            }
        }
    }
    // Reconnect: jeder Tick verbindet jede markierte Verbindung ohne offene Sitzung neu
    if !app.reconnect_ids.is_empty() && !app.locked {
        if app.last_reconnect_tick.elapsed().as_secs() >= reconnect_time(app) {
            app.last_reconnect_tick = Instant::now();
            // Inzwischen gelöscht oder nicht mehr freigegeben: nicht ewig weiter versuchen
            let gone: Vec<String> = app.reconnect_ids.iter().filter(|id| app.conn(id).is_none_or(|c| c.deleted)).cloned().collect();
            app.reconnect_ids.retain(|id| !gone.contains(id));
            for id in app.reconnect_ids.clone() {
                if app.sessions.for_connection(&id).is_empty() && !app.launching.iter().any(|x| same_id(x, &id)) {
                    app.connect(&id, None);
                }
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }
    if app.tab_swap {
        let secs = tab_swap_time(app);
        // Reihenfolge der geöffneten Sitzungen; kein Wechsel, solange kein Sitzungs-Tab aktiv ist
        let mut sessions: Vec<(usize, u64)> = app
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(i, t)| match t {
                Tab::Session { id } => Some((i, *id as u64)),
                _ => None,
            })
            .collect();
        sessions.sort_by_key(|(_, id)| *id);
        let current = sessions.iter().position(|(i, _)| *i == app.active_tab);
        if app.last_swap.elapsed().as_secs() >= secs {
            app.last_swap = Instant::now();
            if let (true, Some(pos)) = (sessions.len() >= 2, current) {
                app.active_tab = sessions[(pos + 1) % sessions.len()].0;
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }
    if idle_lock_armed(app) {
        if app.last_idle_check.elapsed().as_secs() >= 1 {
            app.last_idle_check = Instant::now();
            idle_lock(app, crate::winutil::idle_seconds());
        }
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
    }
    // Server-Datenbank: abfragen, beim Aktivieren des Fensters sofort
    if app.db.remote().is_some() {
        let focused = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(true))));
        app.poll_remote(focused);
        ctx.request_repaint_after(std::time::Duration::from_secs(crate::server::remote::POLL_SECS));
    }
    if app.screenshot.is_none() && app.last_size_save.elapsed().as_secs() >= 5 {
        app.last_size_save = Instant::now();
        let (size, maximized) = ctx.input(|i| (i.viewport().inner_rect.map(|r| r.size()), i.viewport().maximized.unwrap_or(false)));
        if let Some(sz) = size.filter(|_| !maximized) {
            // Samt Titelleiste; steckt das Menü darin, gehört sie schon zum Bild
            let bar = if app.cfg_bool(TITLE_KEY) { 0.0 } else { 30.0 };
            let v = format!("{:.0}:{:.0}", sz.y + bar, sz.x);
            if app.cfg_str("MainFormSize") != v {
                app.set_cfg("MainFormSize", &v);
            }
        }
        app.keep_window_place();
    }
}

/// Platz des Hauptfensters, Einstellung je PC (`dbreg::UI_KEYS`), Format von `placement::Place`.
pub const PLACE_KEY: &str = "MainFormPlace";
/// Ansicht > Menü in der Titelleiste
pub const TITLE_KEY: &str = "MenuInTitleBar";
/// Ansicht > Nur ein Menüknopf
pub const SINGLE_MENU_KEY: &str = "SingleMenuButton";
/// Schloss neben den Fensterknöpfen: Größe des Hauptfensters gesperrt
pub const LOCK_SIZE_KEY: &str = "LockWindowSize";

/// Gewählte Themes aus den Einstellungen `Design`, `Look` und `Gloss`.
pub fn choice(cfg: impl Fn(&str) -> String) -> Choice {
    // "Dunkel" steht noch in alten Datenbanken
    let mode = if cfg("Design") == "Dunkel" { ThemeMode::Dark } else { ThemeMode::from_setting(&cfg("Design")) };
    Choice::new(mode, &cfg("Look"), cfg("Gloss") != "False")
}

/// Schriftgröße in Prozent aus der Einstellung `TextSize`.
pub fn text_size(setting: &str) -> u32 {
    frameject::view::known_size(setting.trim().parse().unwrap_or(frameject::view::STANDARD_SIZE))
}

/// Kennwort des Administrators der Demo
pub const DEMO_PASSWORD: &str = "demo";
/// Kennwort der weiteren Konten der Demo (`seed_demo`); mindestens 8 Zeichen wie jedes neue.
pub const DEMO_USER_PASSWORD: &str = "demodemo";

/// Benutzernamen der weiteren Konten der Demo
pub fn demo_editor() -> &'static str {
    sample("bearbeiter", "editor")
}

pub fn demo_reader() -> &'static str {
    sample("leser", "reader")
}

/// Beispieldaten für den Bildschirmfoto-Modus (`App::demo`), über die Methoden von `Store`. Dazu
/// die Konten `bearbeiter` und `leser` (Kennwort `DEMO_USER_PASSWORD`), fertig eingerichtet:
/// angelegt mit Startkennwort und mit dessen Pflichtwechsel, wie im Betrieb.
pub fn seed_demo(store: &dyn crate::store::Store) {
    // Zugangsdaten mit Kennwort, damit Fotos die Leser-Sperre zeigen (REMOTEJECT_DIALOG=credentials)
    let mut cr = Credential::new(Protocol::Rdp, true);
    cr.name = sample("Domänen-Admin", "Domain admin").into();
    cr.username = "administrator".into();
    cr.domain = sample("firma.local", "example.local").into();
    cr.password = "Demo-Kennwort-1".into();
    if let Err(e) = store.save_credential(&cr) {
        eprintln!("Demo-Datenbank: {e}");
    }
    let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
    c.name = "W11-PC".into();
    c.target = "192.0.2.213".into();
    c.credential = Some(cr.id.clone());
    if let Err(e) = store.save_connection(&c) {
        eprintln!("Demo-Datenbank: {e}");
    }
    let Some(ops) = store.file() else { return };
    use crate::dbfile::file::{DbFile, Login, Required, Role};
    for (user, display, role) in [(demo_editor(), sample("Bearbeiter", "Editor"), Role::Editor), (demo_reader(), sample("Leser", "Reader"), Role::Reader)] {
        let start = crate::dbfile::accounts::generate_start_password();
        let res = ops.add_user(user, display, role, Required::default(), &start).and_then(|_| {
            let old = Login { password: start.clone(), ..Default::default() };
            let (file, _) = DbFile::open(ops.path(), user, &old)?;
            file.change_own_password(&old, DEMO_USER_PASSWORD).map(|_| ())
        });
        if let Err(e) = res {
            eprintln!("Demo-Konto {user}: {e}");
        }
    }
    // Geschützter Ordner (Schloss im Baum, REMOTEJECT_DIALOG=access): außer den Administratoren nur
    // `bearbeiter`, und der darf darin nur lesen; `leser` sieht ihn gar nicht, auch nicht seine
    // Zugangsdaten oder seine Verbindung in der Sprungliste
    let mut f = Folder::new(ROOT_FOLDER, sample("Rechenzentrum", "Data center"));
    let mut rz = Credential::new(Protocol::Rdp, true);
    rz.name = sample("RZ-Admin", "DC admin").into();
    rz.username = sample("rz-admin", "dc-admin").into();
    rz.scope = f.id.clone();
    f.credentials = vec![rz.id.clone()];
    let mut dc = Connection::new(&f.id, Protocol::Rdp);
    dc.name = "DC-01".into();
    dc.target = "192.0.2.10".into();
    dc.jumplist = true;
    let editor = ops.users().into_iter().find(|u| u.username == demo_editor()).map(|u| u.id);
    let res = store
        .save_folder(&f)
        .and_then(|_| store.save_credential(&rz))
        .and_then(|_| store.save_connection(&dc))
        .and_then(|_| ops.set_folder_access(&f.id, true, editor.into_iter().map(|id| (id, false)).collect()));
    if let Err(e) = res {
        eprintln!("Demo-Datenbank: {e}");
    }
    // Persönliche Bereiche (REMOTEJECT_DIALOG=personal): `admin` und `leser` je einer mit einer
    // Verbindung, `bearbeiter` keiner. Zuletzt, damit die erste Verbindung der Demo im Team liegt.
    // Den Wiederherstellungscode braucht die Demo nicht
    let leser = DbFile::open(ops.path(), demo_reader(), &Login { password: DEMO_USER_PASSWORD.into(), ..Default::default() })
        .map(|(file, _)| crate::dbfile::store::FileStore::new(file, crate::dbfile::local::LocalState::open_memory()));
    let res = demo_area(store, sample("Labor-VM", "Lab VM"), "192.0.2.5").and_then(|_| leser.and_then(|l| demo_area(&l, sample("Mein Arbeitsplatz", "My workstation"), "192.168.60.42")));
    if let Err(e) = res {
        eprintln!("Demo-Bereich: {e}");
    }
    // Favoriten von `admin` (REMOTEJECT_DIALOG=favorites): zwei Verbindungen aus dem Team-Baum
    for id in [&c.id, &dc.id] {
        if let Err(e) = ops.set_favorite(id, true) {
            eprintln!("Demo-Favorit: {e}");
        }
    }
}

/// Persönlicher Bereich des Kontos hinter `store` mit einer RDP-Verbindung (`seed_demo`).
fn demo_area(store: &dyn crate::store::Store, name: &str, target: &str) -> Result<(), Fault> {
    let ops = store.file().ok_or("keine Datei")?;
    ops.create_personal_area()?;
    let id = ops.personal_area().ok_or("Bereich nicht offen")?;
    let mut c = Connection::new(&id, Protocol::Rdp);
    c.name = name.into();
    c.target = target.into();
    store.save_connection(&c)
}

/// Die Demo-Datenbank als `user` (Konto aus `seed_demo`) öffnen.
fn demo_login(demo: &DemoFiles, user: &str) -> Result<crate::dbfile::store::FileStore, String> {
    let login = crate::dbfile::file::Login { password: DEMO_USER_PASSWORD.into(), ..Default::default() };
    let (file, _) = crate::dbfile::file::DbFile::open(&demo.file, user, &login)?;
    let local = crate::dbfile::local::LocalState::open(&demo.dir, &file.db_id())?;
    Ok(crate::dbfile::store::FileStore::new(file, local))
}

#[cfg(test)]
impl App {
    /// Die Demo-Datenbank dieses Programms zusätzlich als `user` (Konto aus `seed_demo`) öffnen:
    /// was sieht ein anderes Konto?
    pub(crate) fn demo_store_as(&self, user: &str) -> Result<crate::dbfile::store::FileStore, String> {
        demo_login(self.demo.as_ref().ok_or("keine Demo")?, user)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Datenordner des laufenden Tests (Name aus dem Testnamen, ein Ordner je Test).
    fn test_dir() -> std::path::PathBuf {
        let name = std::thread::current().name().unwrap_or("test").rsplit("::").next().unwrap_or("test").to_string();
        std::env::temp_dir().join(format!("rdpm-app-{}-{name}", std::process::id()))
    }

    /// Neustart im Testordner: Liste von der Platte, wie `main.rs` (Datenbankdatei: Anmeldebildschirm).
    fn test_app() -> App {
        App::new(&egui::Context::default(), None)
    }

    /// Neustart wie `test_app`, dann mit dem Kennwort der Testdatenbank angemeldet.
    fn test_app_logged_in() -> App {
        let mut app = test_app();
        crate::testutil::login(&mut app);
        app
    }

    /// Leerer Testordner als `REMOTEJECT_DATA`, darin `test.rdpdb` angemeldet
    /// (`testutil::open_app`). Die Sperre gilt, solange der Test die Rückgabe hält: die Variable
    /// gilt für den ganzen Prozess.
    pub(crate) fn test_app_with_data_dir() -> (App, std::sync::MutexGuard<'static, ()>) {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (crate::testutil::open_app(&dir), g)
    }

    /// Leerer Datenordner ohne `databases.json`: Start ohne Datenbank, nichts wird angelegt.
    #[test]
    fn starts_empty_without_registry() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &dir);
        let app = App::new(&egui::Context::default(), None);
        assert!(app.no_db() && app.placeholder && !app.locked);
        assert!(matches!(app.db.file(), None));
        drop(app);
        assert!(!dir.join(crate::dbreg::FILE).exists(), "databases.json nicht geschrieben");
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none(), "nichts angelegt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Datenordner einer alten Version: `databases.json` nur mit einem Eintrag `local`, daneben
    /// `SqLiteDatabase.db3`. Start ohne Fehler und ohne Datenbank, die alte Datei bleibt, wie sie war.
    #[test]
    fn old_data_dir_starts_empty() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &dir);
        let old = dir.join("SqLiteDatabase.db3");
        std::fs::write(&old, b"").unwrap();
        std::fs::write(dir.join(crate::dbreg::FILE), r#"{"active":0,"list":[{"kind":"local","path":"SqLiteDatabase.db3","name":"Standard"}]}"#).unwrap();
        let stamp = |p: &std::path::Path| std::fs::metadata(p).map(|m| (m.len(), m.modified().unwrap())).unwrap();
        let before = stamp(&old);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let app = App::new(&egui::Context::default(), None);
        assert!(app.no_db() && app.placeholder && !app.locked && app.login.is_none());
        assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty(), "keine Meldung");
        drop(app);
        assert_eq!(stamp(&old), before, "alte Datei unverändert");
        assert!(!dir.join("SqLiteDatabase.db3-wal").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Der Platzhalter liest leer und lehnt jedes Schreiben ab.
    #[test]
    fn empty_store_refuses_writes() {
        use crate::store::Store;
        let s = crate::store::Empty;
        let err = s.save_folder(&Folder::new(ROOT_FOLDER, "A")).unwrap_err();
        assert!(["Keine Datenbank geöffnet.", "No database open."].contains(&err.as_str()), "{err}");
        assert!(s.save_connection(&Connection::new(ROOT_FOLDER, Protocol::Rdp)).is_err());
        assert!(s.load_folders().is_empty() && s.load_connections().is_empty() && s.all_settings().is_empty());
        assert!(s.file().is_none());
    }

    /// Bildschirmfoto-Modus: Demo-Datenbank im Format `.rdpdb` mit Verbindungen, die Datei ist
    /// nach dem Fallenlassen weg.
    #[test]
    fn demo_has_connections() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &dir);
        let app = App::demo_as(&egui::Context::default(), dir.join("demo.png"), None);
        assert!(!app.conns.is_empty());
        assert!(app.db.file().is_some() && app.db_ready());
        let file = std::path::PathBuf::from(app.db.location());
        assert!(file.is_file() && crate::dbfile::file::is_db_file(&file));
        let local = std::env::temp_dir().join(format!("rdpm-demo-{}", std::process::id()));
        assert!(local.is_dir(), "lokale Datei der Demo");
        drop(app);
        assert!(!file.exists(), "Demo-Datei beim Fallenlassen gelöscht");
        assert!(!local.exists(), "Ordner der lokalen Datei beim Fallenlassen gelöscht");
        assert!(!dir.join(crate::dbreg::FILE).exists(), "Datenordner unberührt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ende ohne Drop (Bildschirmfoto kam nicht an, `process::exit`): `remove_demo` räumt vorher
    /// Demo-Datei und Ordner der lokalen Datei weg.
    #[test]
    fn remove_demo_deletes_files() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &dir);
        let mut app = App::demo_as(&egui::Context::default(), dir.join("demo.png"), None);
        let file = std::path::PathBuf::from(app.db.location());
        let local = std::env::temp_dir().join(format!("rdpm-demo-{}", std::process::id()));
        assert!(file.is_file() && local.is_dir());
        app.remove_demo();
        assert!(!file.exists() && !local.exists());
        assert!(app.db.file().is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn new_db_req(file: &str) -> NewDb {
        NewDb {
            name: "IT".into(),
            path: test_dir().join(file),
            user: "admin".into(),
            display: "Admin".into(),
            password: "pw-test-1".into(),
            keyfile: None,
            create_keyfile: false,
            overwrite: false,
            remember: false,
        }
    }

    #[test]
    fn db_create_switch_and_login() {
        // Testdatenbank aktiv, dann eine zweite anlegen
        let (mut app, _g) = test_app_with_data_dir();
        let local_conns = app.conns.len();
        app.create_db(&new_db_req("it.rdpdb")).unwrap();
        assert!(app.db.file().is_some());
        assert_eq!(app.db_name(), "IT");
        assert_eq!(app.db_reg.list[1].user, "admin");
        // Option nur in der Datenbank gesetzt
        app.set_cfg("MinimizeToTray", "True");
        // zurück zur Testdatenbank: deren Optionen, die neue bleibt geparkt
        app.switch_db(0).unwrap();
        assert_eq!(app.db_name(), "Test");
        assert_ne!(app.cfg_str("MinimizeToTray"), "True");
        assert_eq!(app.conns.len(), local_conns);
        // wieder zur Datenbank: keine erneute Anmeldung
        app.switch_db(1).unwrap();
        assert!(app.login.is_none() && !app.locked);
        assert_eq!(app.cfg_str("MinimizeToTray"), "True");
        // Vorhandene Datei wird ohne ausdrückliche Zustimmung nie ersetzt
        app.switch_db(0).unwrap();
        let err = app.create_db(&new_db_req("it.rdpdb")).unwrap_err();
        assert!(err.contains("gibt es schon") || err.contains("already exists"), "{err}");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn db_needs_login_after_restart() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("it2.rdpdb")).unwrap();
        let i = app.db_reg.active;
        drop(app);
        let mut app = test_app(); // Neustart, Registry von Platte
        app.switch_db(i).unwrap();
        assert!(app.locked && app.login.is_some());
        assert!(app.placeholder && !app.db_ready(), "Menüs ruhen bis zur Anmeldung");
        app.login.as_mut().unwrap().password = "falsch".into();
        app.login_submit_blocking();
        assert!(app.login.as_ref().unwrap().error.is_some());
        assert!(app.locked);
        app.login.as_mut().unwrap().password = "pw-test-1".into();
        app.login_submit_blocking();
        assert!(!app.locked && app.db.file().is_some());
        assert!(app.login.is_none() && app.db_ready());
        // Sperren und Entsperren prüft das Konto der Datenbank
        app.lock();
        assert!(!app.unlock(&pw("falsch")));
        assert!(app.unlock(&pw("pw-test-1")) && !app.locked);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// "Andere Datenbank" führt zur bisherigen, noch angemeldeten Datenbank zurück, entsperrt.
    /// Menüs ruhen, solange die Anmeldung offen ist.
    #[test]
    fn login_cancel_returns_to_open_db() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("cancel.rdpdb")).unwrap();
        app.switch_db(0).unwrap();
        app.parked.clear(); // abgemeldet, wie nach einem Neustart
        app.switch_db(1).unwrap();
        assert!(app.locked && !app.db_ready() && app.login.is_some());
        app.lock_input = "Rest".into();
        app.login_cancel(None).unwrap();
        assert!(!app.locked && app.db_ready() && app.login.is_none() && app.lock_input.is_empty());
        assert_eq!((app.db_reg.active, app.db_name().as_str()), (0, "Test"));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Konto mit Schlüsseldatei: der Sperrbildschirm verlangt sie dazu, vorbelegt aus der Liste.
    /// Fehlt sie, sagt die Meldung das; woanders gefunden, merkt sich die Liste den neuen Pfad.
    #[test]
    fn unlock_reports_missing_keyfile() {
        let (mut app, _g) = test_app_with_data_dir();
        let key = test_dir().join("admin.key");
        app.create_db(&NewDb { keyfile: Some(key.clone()), create_keyfile: true, ..new_db_req("kf.rdpdb") }).unwrap();
        assert!(key.is_file());
        app.lock();
        assert_eq!(app.lock_keyfile, app.db_reg.list[app.db_reg.active].keyfile, "vorbelegt aus der Liste");
        assert!(!app.lock_keyfile.is_empty());
        assert!(!app.unlock(&pw("pw-test-1")), "ohne Schlüsseldatei hilft das Kennwort allein nicht");
        app.lock_input = "pw-test-1".into();
        app.unlock_submit();
        assert!(!app.locked && app.lock_error.is_none(), "mit Schlüsseldatei: {:?}", app.lock_error);
        app.lock();
        let moved = test_dir().join("weg.key");
        std::fs::rename(&key, &moved).unwrap();
        app.lock_input = "pw-test-1".into();
        app.unlock_submit();
        assert!(app.locked);
        let msg = app.lock_error.clone().unwrap_or_default();
        assert!(msg.contains(&key.display().to_string()) && (msg.contains("Schlüsseldatei") || msg.contains("key file")), "{msg}");
        app.lock_keyfile = moved.display().to_string();
        app.lock_input = "pw-test-1".into();
        app.unlock_submit();
        assert!(!app.locked && app.db_ready());
        assert_eq!(app.db_reg.list[app.db_reg.active].keyfile, moved.display().to_string());
        assert_eq!(crate::dbreg::Registry::load(&test_dir()).list[app.db_reg.active].keyfile, moved.display().to_string());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Konto mit Schlüsseldatei: scheitert das Entsperren mit angegebener Schlüsseldatei, kann
    /// Kennwort oder Datei falsch sein, die Meldung nennt beides. Wird die Datei nicht gefunden,
    /// bleibt das eingegebene Kennwort stehen.
    #[test]
    fn unlock_keyfile_wrong_names_both() {
        let (mut app, _g) = test_app_with_data_dir();
        let key = test_dir().join("admin.key");
        app.create_db(&NewDb { keyfile: Some(key.clone()), create_keyfile: true, ..new_db_req("kf2.rdpdb") }).unwrap();
        let other = test_dir().join("andere.key");
        crate::dbfile::file::create_keyfile(&other).unwrap();
        app.lock();
        // Falsche Schlüsseldatei, richtiges Kennwort
        app.lock_keyfile = other.display().to_string();
        app.lock_input = "pw-test-1".into();
        app.unlock_submit();
        assert!(app.locked);
        assert_eq!(app.lock_error.as_deref(), Some("Kennwort oder Schlüsseldatei falsch."));
        // Richtige Schlüsseldatei, falsches Kennwort
        app.lock_keyfile = key.display().to_string();
        app.lock_input = "falsch".into();
        app.unlock_submit();
        assert_eq!(app.lock_error.as_deref(), Some("Kennwort oder Schlüsseldatei falsch."));
        assert!(app.lock_input.is_empty(), "nach der Prüfung leer");
        // Schlüsseldatei nicht gefunden: das Kennwort bleibt stehen
        app.lock_keyfile = test_dir().join("fehlt.key").display().to_string();
        app.lock_input = "pw-test-1".into();
        app.unlock_submit();
        assert!(app.locked && app.lock_error.is_some());
        assert_eq!(app.lock_input, "pw-test-1");
        app.lock_keyfile = key.display().to_string();
        app.unlock_submit();
        assert!(!app.locked && app.db_ready());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Scheitert das Anlegen, bleibt keine eben erzeugte Schlüsseldatei liegen.
    #[test]
    fn create_failure_removes_new_keyfile() {
        let (mut app, _g) = test_app_with_data_dir();
        let key = test_dir().join("neu.key");
        let req = NewDb { path: test_dir().join("fehlt").join("x.rdpdb"), keyfile: Some(key.clone()), create_keyfile: true, ..new_db_req("unused.rdpdb") };
        assert!(app.create_db(&req).is_err());
        assert!(!key.exists(), "Schlüsseldatei wieder entfernt");
        assert!(app.db_name() == "Test" && app.db_reg.active == 0 && app.db_reg.list.len() == 1);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Zwei Datenbanken: Daten und Einstellungen getrennt, Liste überlebt den Neustart,
    /// Umbenennen, Entfernen und wieder Öffnen.
    #[test]
    fn switch_between_databases() {
        let (mut app, _g) = test_app_with_data_dir();
        let dir = test_dir();
        assert_eq!(app.db_name(), "Test");
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "In Test".into();
        app.db.save_connection(&c).unwrap();
        app.reload_all();
        app.set_cfg_bool("ShowOverviewOnStart", false);

        app.create_db(&NewDb { name: "Kunde A".into(), ..new_db_req("Kunde A.rdpdb") }).unwrap();
        assert_eq!(app.db_name(), "Kunde A");
        assert_eq!((app.db_reg.list.len(), app.db_reg.active), (2, 1));
        assert!(!app.conns.iter().any(|x| x.id == c.id), "Verbindung gehört zur anderen Datenbank");
        assert!(dir.join("Kunde A.rdpdb").is_file());
        app.set_cfg_bool("ShowOverviewOnStart", true);

        app.switch_db(0).unwrap();
        assert!(app.conns.iter().any(|x| x.id == c.id));
        assert!(!app.cfg_bool("ShowOverviewOnStart"), "Einstellungen je Datenbank");
        let reg = crate::dbreg::Registry::load(&dir);
        assert_eq!((reg.active, reg.list[1].name.as_str()), (0, "Kunde A"));

        app.switch_db(1).unwrap();
        app.rename_db("Kunde B");
        assert_eq!(app.db_name(), "Kunde B");
        assert_eq!(crate::dbreg::Registry::load(&dir).list[1].name, "Kunde B");
        assert!(!app.forget_db(1), "aktive Datenbank bleibt in der Liste");
        app.switch_db(0).unwrap();
        assert!(app.forget_db(1));
        assert!(dir.join("Kunde A.rdpdb").is_file(), "Datei bleibt liegen");

        // Wieder öffnen: Anmeldung, danach kommt der Name aus der Datenbank
        app.open_db_file(&dir.join("Kunde A.rdpdb")).unwrap();
        let l = app.login.as_mut().expect("Anmeldebildschirm");
        l.user = "admin".into();
        l.password = "pw-test-1".into();
        app.login_submit_blocking();
        assert!(app.db_ready());
        assert_eq!(app.db_name(), "Kunde B");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Eine Datei in einem anderen Format (alte `.db3`) wird nicht geöffnet, nicht angefasst und
    /// nicht in die Liste aufgenommen.
    #[test]
    fn open_db_file_rejects_old_format() {
        let (mut app, _g) = test_app_with_data_dir();
        let old = test_dir().join("Alt.db3");
        rusqlite::Connection::open(&old).unwrap().execute_batch("CREATE TABLE Folders(Id TEXT)").unwrap();
        let before = std::fs::read(&old).unwrap();
        let reg = app.db_reg.clone();
        let err = app.open_db_file(&old).unwrap_err();
        assert!(err.contains("keine Remoteject-Datenbank") || err.contains("not a Remoteject database"), "{err}");
        assert_eq!(app.db_reg, reg);
        assert!(app.db_ready() && app.login.is_none());
        assert_eq!(std::fs::read(&old).unwrap(), before);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn switch_closes_dialogs() {
        let (mut app, _g) = test_app_with_data_dir();
        crate::dialogs::options::open(&mut app);
        app.ask("Frage", "Text", Box::new(|app: &mut App| app.set_cfg("Rueckruf", "ja")));
        app.after.push(Box::new(|app: &mut App| app.set_cfg("Rueckruf", "ja")));
        app.dialogs.append(&mut app.new_dialogs);
        app.ask("Frage 2", "Text", Box::new(|app: &mut App| app.set_cfg("Rueckruf", "ja")));
        assert_eq!((app.dialogs.len(), app.new_dialogs.len(), app.after.len()), (2, 1, 1));
        app.create_db(&new_db_req("dlg.rdpdb")).unwrap();
        assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty() && app.after.is_empty());
        app.run_dialogs(&egui::Context::default());
        assert!(app.cfg_str("Rueckruf").is_empty());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    struct SwitchDlg(usize);

    impl DialogView for SwitchDlg {
        fn show(&mut self, _: &egui::Context, app: &mut App) -> bool {
            app.switch_db(self.0).unwrap();
            true
        }
    }

    struct WitnessDlg(std::rc::Rc<std::cell::Cell<bool>>);

    impl DialogView for WitnessDlg {
        fn show(&mut self, _: &egui::Context, _: &mut App) -> bool {
            self.0.set(true);
            true
        }
    }

    /// Wechselt ein Dialog die Datenbank, zeichnet kein weiterer Dialog mehr und kein Rückruf läuft.
    #[test]
    fn dialog_switching_database_drops_the_rest() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { name: "B".into(), ..new_db_req("b.rdpdb") }).unwrap();
        app.switch_db(0).unwrap();
        let shown = std::rc::Rc::new(std::cell::Cell::new(false));
        app.dialogs.push(Box::new(SwitchDlg(1)));
        app.dialogs.push(Box::new(WitnessDlg(shown.clone())));
        app.after.push(Box::new(|app: &mut App| app.set_cfg("Rueckruf", "ja")));
        app.run_dialogs(&egui::Context::default());
        assert_eq!(app.db_reg.active, 1);
        assert!(!shown.get() && app.dialogs.is_empty() && app.after.is_empty());
        assert!(app.cfg_str("Rueckruf").is_empty());
        // Ohne Wechsel bleibt alles wie gehabt
        app.dialogs.push(Box::new(WitnessDlg(shown.clone())));
        app.after.push(Box::new(|app: &mut App| app.set_cfg("Rueckruf", "ja")));
        app.run_dialogs(&egui::Context::default());
        assert!(shown.get() && app.dialogs.len() == 1 && app.cfg_str("Rueckruf") == "ja");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Legt eine Datenbank an (Wechsel) und öffnet danach einen Dialog, wie ein Dialog, der nach
    /// dem Wechsel ein Ergebnis zeigt.
    struct CreateDlg(std::rc::Rc<std::cell::Cell<bool>>);

    impl DialogView for CreateDlg {
        fn show(&mut self, _: &egui::Context, app: &mut App) -> bool {
            app.create_db(&new_db_req("dlg.rdpdb")).unwrap();
            app.open_dialog(Box::new(WitnessDlg(self.0.clone())));
            false
        }
    }

    /// Ein Dialog, der nach dem Wechsel der Datenbank entsteht, bleibt stehen, ob der Wechsel aus
    /// einem Dialog kommt oder aus einem Rückruf (etwa nach "Ersetzen? Ja").
    #[test]
    fn dialog_after_switch_survives() {
        let (mut app, _g) = test_app_with_data_dir();
        let shown = std::rc::Rc::new(std::cell::Cell::new(false));
        app.dialogs.push(Box::new(CreateDlg(shown.clone())));
        app.run_dialogs(&egui::Context::default());
        assert_eq!(app.db_reg.active, 1);
        assert_eq!(app.dialogs.len(), 1, "nur der neue Dialog");
        app.run_dialogs(&egui::Context::default());
        assert!(shown.get() && app.dialogs.len() == 1);

        // Rückruf: zurück zur ersten Datenbank, dann anlegen wie nach der Rückfrage
        app.switch_db(0).unwrap();
        let shown = std::rc::Rc::new(std::cell::Cell::new(false));
        let witness = shown.clone();
        app.after.push(Box::new(move |app: &mut App| {
            app.create_db(&new_db_req("rueckruf.rdpdb")).unwrap();
            app.open_dialog(Box::new(WitnessDlg(witness)));
        }));
        app.run_dialogs(&egui::Context::default());
        assert_eq!(app.db_reg.active, 2);
        app.run_dialogs(&egui::Context::default());
        app.run_dialogs(&egui::Context::default());
        assert!(shown.get() && app.dialogs.len() == 1, "Dialog steht");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gesperrt: Menüs ruhen wie bei der Anmeldung, Entsperren verlangt das Kennwort.
    #[test]
    fn db_ready_on_lock_screen() {
        let (mut app, _g) = test_app_with_data_dir();
        assert!(app.db_ready());
        app.lock();
        assert!(!app.db_ready(), "gesperrt: Menüs ruhen");
        assert!(!app.unlock(&pw("")), "ohne Kennwort bleibt es gesperrt");
        assert!(app.unlock(&pw(crate::testutil::PASSWORD)) && app.db_ready());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Geparkte Datenbank: ohne Sperren dazwischen zurück ohne Anmeldung, nach einem Sperren
    /// nur über den Sperrbildschirm.
    #[test]
    fn parked_db_relocks_after_lock() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("epoch.rdpdb")).unwrap();
        app.switch_db(0).unwrap();
        app.switch_db(1).unwrap();
        assert!(!app.locked && app.db_ready() && !app.folders.is_empty(), "nicht gesperrt: direkt zurück");
        app.switch_db(0).unwrap();
        app.lock();
        assert!(app.unlock(&pw(crate::testutil::PASSWORD)));
        app.switch_db(1).unwrap();
        assert!(app.locked && app.login.is_none() && app.db.file().is_some());
        assert!(app.folders.is_empty() && !app.db_ready());
        assert!(!app.unlock(&pw("falsch")) && app.locked);
        assert!(app.unlock(&pw("pw-test-1")) && !app.locked && !app.folders.is_empty());
        // Gesperrt, als sie aktiv war: das zählt nicht nach dem Parken
        app.switch_db(0).unwrap();
        app.switch_db(1).unwrap();
        assert!(!app.locked);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Sperren schließt offene Dialoge, Rückfragen und Rückrufe. Gesperrt lässt sich keine neue
    /// Datenbank anlegen (früher ein Weg am Sperrbildschirm vorbei über einen offenen Dialog).
    #[test]
    fn lock_closes_dialogs_and_refuses_new_db() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("gesperrt.rdpdb")).unwrap();
        let locked_db = app.db_reg.active;
        crate::dialogs::database::new_database(&mut app);
        app.after.push(Box::new(|app: &mut App| app.set_cfg("Rueckruf", "ja")));
        app.dialogs.append(&mut app.new_dialogs);
        app.ask("Frage", "Text", Box::new(|app: &mut App| app.set_cfg("Rueckruf", "ja")));
        app.lock();
        assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty() && app.after.is_empty());
        assert!(app.create_db(&NewDb { name: "Neu".into(), ..new_db_req("neu.rdpdb") }).is_err());
        assert!(!test_dir().join("neu.rdpdb").exists(), "nichts angelegt");
        assert!(app.locked && app.db_reg.active == locked_db && app.db_reg.list.len() == 2);
        assert!(!app.unlock(&pw("falsch")));
        assert!(app.unlock(&pw("pw-test-1")) && !app.locked && !app.folders.is_empty());
        assert!(app.cfg_str("Rueckruf").is_empty());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Datenbank ohne Namen: Umschalten schreibt nichts in die Datenbankdatei. Options- und
    /// Ansichtsteil stehen schon im Konto, sonst schriebe das erste Öffnen sie einmal (Umstieg).
    #[test]
    fn switch_to_unnamed_db_writes_nothing() {
        use crate::dbfile::file::{Login, DbFile};
        let (mut app, _g) = test_app_with_data_dir();
        let p = test_dir().join("ohne-name.rdpdb");
        let login = Login { password: "pw-test-1".into(), keyfile: None, ..Default::default() };
        let f = DbFile::create(&p, "", "admin", "Admin", &login, crate::dbfile::crypto::KdfParams::minimum()).unwrap();
        f.set_own_prefs(&crate::dbfile::prefs::Prefs { options: Some(Default::default()), view: Some(Default::default()), ..Default::default() }).unwrap();
        let local = crate::dbfile::local::LocalState::open(&crate::winutil::data_dir(), &f.db_id()).unwrap();
        let store = crate::dbfile::store::FileStore::new(f, local);
        let before = std::fs::read(&p).unwrap();
        let i = app.db_reg.add(&p, "Ohne Name", "admin", "", &crate::winutil::data_dir());
        app.switch_db_to(i, Box::new(store), None, false);
        assert_eq!(app.db_name(), "Ohne Name");
        app.switch_db(0).unwrap();
        app.switch_db(i).unwrap();
        assert!(app.db.file().is_some());
        assert_eq!(std::fs::read(&p).unwrap(), before);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Aus der Liste entfernen verschiebt die Indizes geparkter Datenbanken mit.
    #[test]
    fn forget_db_reindexes_parked() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { name: "A".into(), ..new_db_req("a.rdpdb") }).unwrap();
        app.create_db(&new_db_req("forget.rdpdb")).unwrap();
        assert_eq!(app.db_reg.active, 2);
        app.switch_db(0).unwrap();
        assert!(app.parked.contains_key(&2));
        assert!(app.forget_db(1));
        assert!(app.parked.contains_key(&1) && !app.parked.contains_key(&2));
        app.switch_db(1).unwrap();
        assert!(app.login.is_none() && !app.locked && app.db.file().is_some());
        assert_eq!(app.db_name(), "IT");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Datei > Schließen: keine Datenbank offen, Menüs ruhen, Sitzungs-Tabs laufen weiter, Design
    /// und Baumbreite bleiben, `closed` steht in `databases.json`. Ohne Datenbank kein Sperren.
    #[test]
    fn close_db_keeps_sessions() {
        let (mut app, _g) = test_app_with_data_dir();
        app.set_look(Choice { mode: ThemeMode::Dark, ..app.look });
        app.tree_width = 321.0;
        app.tabs.push(Tab::Session { id: 42 });
        app.open_tab(Box::new(crate::tabs::overview::OverviewTab::default()));
        app.selected = Some(Node::Folder(ROOT_FOLDER.into()));
        app.restore_mode = true;
        assert!(!app.no_db() && !app.folders.is_empty());
        app.close_db();
        assert!(app.no_db() && !app.db_ready() && app.placeholder && !app.locked);
        assert!(matches!(app.tabs.as_slice(), [Tab::Session { id: 42 }]));
        assert!(app.folders.is_empty() && app.conns.is_empty() && app.selected.is_none() && !app.restore_mode);
        assert_eq!(app.look.mode, ThemeMode::Dark);
        assert_eq!(app.tree_width, 321.0);
        assert!(crate::dbreg::Registry::load(&test_dir()).closed);
        assert!(["Keine Datenbank", "No database"].contains(&app.db_name().as_str()));
        app.lock();
        assert!(!app.locked, "ohne Datenbank kein Sperren");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Datei > Schließen sichert die Datenbank automatisch nach ihrer Einstellung, wie das Beenden.
    #[test]
    fn close_db_auto_backup() {
        let (mut app, _g) = test_app_with_data_dir();
        let target = test_dir().join("Sicherungen");
        app.set_cfg("AutoBackupFileCount", "2");
        app.set_cfg("AutoBackupPath", &target.display().to_string());
        let id = app.db.file().unwrap().db_id();
        app.close_db();
        assert!(app.no_db());
        assert!(target.join(&id).join("rdpBackup_1.zip").is_file(), "gesichert");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Datei > Schließen meldet auch die geparkten Datenbanken ab (gesichert wie beim Beenden):
    /// ohne offene Datenbank gibt es nichts zu sperren, also auch keine angemeldete im Hintergrund.
    /// Zurück geht es nur mit Kennwort.
    #[test]
    fn close_db_signs_out_parked() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("geparkt.rdpdb")).unwrap();
        let (b, b_id) = (app.db_reg.active, app.db.file().unwrap().db_id());
        let target = test_dir().join("Sicherungen");
        app.set_cfg("AutoBackupFileCount", "2");
        app.set_cfg("AutoBackupPath", &target.display().to_string());
        app.switch_db(0).unwrap();
        assert!(app.parked.contains_key(&b));
        app.close_db();
        assert!(app.no_db() && app.parked.is_empty(), "geparkte abgemeldet");
        assert!(target.join(&b_id).join("rdpBackup_1.zip").is_file(), "geparkte gesichert");
        app.switch_db(b).unwrap();
        assert!(app.login.as_ref().is_some_and(|l| l.index == b) && !app.db_ready(), "nur mit Kennwort");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// "Aus Liste entfernen" einer angemeldeten geparkten Datenbank schließt sie: vorher gesichert.
    #[test]
    fn forget_parked_db_backs_up() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("weg.rdpdb")).unwrap();
        let (b, b_id) = (app.db_reg.active, app.db.file().unwrap().db_id());
        let target = test_dir().join("Sicherungen");
        app.set_cfg("AutoBackupFileCount", "2");
        app.set_cfg("AutoBackupPath", &target.display().to_string());
        app.switch_db(0).unwrap();
        assert!(app.forget_db(b) && app.parked.is_empty());
        assert!(target.join(&b_id).join("rdpBackup_1.zip").is_file(), "gesichert");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Ohne offene Datenbank, aber mit geparkter (Stand vor dem Abmelden beim Schließen): Sperren
    /// und die Leerlauf-Sperre melden die geparkte ab, danach geht es nur mit Kennwort zu ihr.
    #[test]
    fn lock_without_db_signs_out_parked() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("hinten.rdpdb")).unwrap();
        let b = app.db_reg.active;
        app.switch_db(0).unwrap();
        let park = |app: &mut App| {
            let kept = app.parked.remove(&b).expect("geparkt");
            app.close_db();
            app.parked.insert(b, kept);
            assert!(app.no_db() && app.parked.contains_key(&b));
        };
        park(&mut app);
        app.lock();
        assert!(app.parked.is_empty() && !app.locked, "abgemeldet, nichts gesperrt");
        // Wieder angemeldet und geparkt, dann Leerlauf
        app.switch_db(b).unwrap();
        app.login.as_mut().unwrap().password = "pw-test-1".into();
        app.login_submit_blocking();
        app.switch_db(0).unwrap();
        crate::testutil::login(&mut app);
        park(&mut app);
        app.cfg.insert("AutoIdleLock".into(), "True".into());
        assert!(idle_lock(&mut app, 24 * 3600));
        assert!(app.parked.is_empty() && app.no_db());
        app.switch_db(b).unwrap();
        assert!(app.login.as_ref().is_some_and(|l| l.index == b), "nur mit Kennwort");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Neustart nach dem Schließen: keine Datenbank offen; Umschalten auf Eintrag 0 öffnet sie und
    /// hebt `closed` auf.
    #[test]
    fn restart_after_close_has_no_db() {
        let (mut app, _g) = test_app_with_data_dir();
        app.close_db();
        drop(app);
        // Wie main.rs: bei `closed` nur der Platzhalter
        let mut app = test_app();
        assert!(app.no_db() && !app.db_ready() && app.folders.is_empty());
        app.switch_db(0).unwrap();
        assert!(!app.no_db() && app.login.is_some(), "Anmeldebildschirm");
        crate::testutil::login(&mut app);
        assert!(!app.no_db() && app.db_ready() && !app.folders.is_empty());
        let reg = crate::dbreg::Registry::load(&test_dir());
        assert!(!reg.closed && reg.list[0].last_used > 0);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Zuletzt verwendet: Umschalten setzt `last_used`, die aktive fehlt in der Liste.
    #[test]
    fn switching_sets_last_used() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { name: "A".into(), ..new_db_req("a.rdpdb") }).unwrap();
        app.create_db(&NewDb { name: "B".into(), ..new_db_req("b.rdpdb") }).unwrap();
        assert!(app.db_reg.list[1].last_used > 0 && app.db_reg.list[2].last_used > 0);
        app.db_reg.list[0].last_used = 0;
        app.switch_db(0).unwrap();
        assert!(app.db_reg.list[0].last_used > 0);
        app.db_reg.list[1].last_used = 100;
        app.db_reg.list[2].last_used = 200;
        assert_eq!(app.db_reg.recent(5), vec![2, 1]);
        app.switch_db(1).unwrap();
        assert_eq!(app.db_reg.recent(5), vec![0, 2]);
        assert_eq!(app.db_reg.recent(1), vec![0]);
        assert_eq!(crate::dbreg::Registry::load(&test_dir()).recent(5), vec![0, 2], "gespeichert");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Aus dem Zustand ohne Datenbank nacheinander in zwei Datenbanken (je mit Anmeldung): der
    /// Platzhalter wird nie geparkt, aus ihm wird nichts übernommen. Eine geschlossene
    /// Datenbank ist abgemeldet.
    #[test]
    fn from_no_db_into_two_databases() {
        let (mut app, _g) = test_app_with_data_dir();
        app.set_cfg("MinimizeToTray", "True");
        app.create_db(&new_db_req("nodb.rdpdb")).unwrap();
        app.switch_db(0).unwrap();
        app.parked.clear(); // abgemeldet, wie nach einem Neustart
        app.close_db();
        assert!(app.parked.is_empty());
        app.switch_db(1).unwrap();
        assert!(app.login.is_some() && !app.no_db() && !app.db_ready());
        app.login.as_mut().unwrap().password = "pw-test-1".into();
        app.login_submit_blocking();
        assert!(app.db.file().is_some() && app.db_ready() && app.parked.is_empty(), "Platzhalter wird nicht geparkt");
        assert_ne!(app.cfg_str("MinimizeToTray"), "True", "Optionen der Datenbank, nicht des Platzhalters");
        app.close_db();
        assert!(app.no_db() && app.parked.is_empty(), "Datenbank fällt beim Schließen weg");
        app.switch_db(0).unwrap();
        crate::testutil::login(&mut app);
        assert!(app.db_name() == "Test" && app.db_ready() && app.parked.is_empty());
        assert_eq!(app.cfg_str("MinimizeToTray"), "True");
        app.close_db();
        app.switch_db(1).unwrap();
        assert!(app.login.is_some(), "nach dem Schließen neu anmelden");
        // Abbrechen führt zurück in den Zustand ohne Datenbank
        app.login_cancel(None).unwrap();
        assert!(app.no_db() && !app.locked);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Ohne Datenbank eine Anmeldung begonnen, dann "Andere Datenbank" mit der zuletzt aktiven:
    /// deren Anmeldung kommt, danach ist sie offen (früher kehrte `switch_db` wortlos zurück).
    #[test]
    fn login_from_no_db_then_last_active() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("zurueck.rdpdb")).unwrap();
        app.switch_db(0).unwrap();
        app.parked.clear();
        app.close_db();
        assert_eq!(app.db_reg.active, 0);
        app.switch_db(1).unwrap();
        assert!(app.login.as_ref().is_some_and(|l| l.index == 1));
        app.login_cancel(Some(0)).unwrap();
        assert!(app.login.as_ref().is_some_and(|l| l.index == 0), "Anmeldung der zuletzt aktiven");
        crate::testutil::login(&mut app);
        assert!(!app.placeholder && app.db_ready() && app.db_name() == "Test" && !app.folders.is_empty());
        assert!(!crate::dbreg::Registry::load(&test_dir()).closed);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Ansicht (Design, Sprache, Leisten ...) steht in `databases.json`, nie in der Datenbank:
    /// überlebt den Neustart, gilt vor der Anmeldung und ohne Datenbank und bleibt beim Umschalten
    /// (die Leisten gehen beim Anlegen ins Konto der neuen Datenbank, Umstieg). Design und Sprache
    /// gelten für das ganze Programm, die Leisten nach der Anmeldung aus dem Konto.
    #[test]
    fn view_settings_are_program_wide() {
        /// Die Sprache gilt für den ganzen Prozess: auch bei einem Fehlschlag wieder Deutsch
        struct German;
        impl Drop for German {
            fn drop(&mut self) {
                crate::i18n::set_lang(crate::i18n::Lang::De);
            }
        }
        let (mut app, _g) = test_app_with_data_dir();
        let _german = German;
        app.set_look(Choice { mode: ThemeMode::Dark, ..app.look });
        app.set_language("en-US");
        app.set_cfg_bool("ShowStatusStrip", false);
        let reg = crate::dbreg::Registry::load(&test_dir());
        assert_eq!(reg.ui.get("Design").map(String::as_str), Some("Dark"));
        assert_eq!(reg.ui.get("Language").map(String::as_str), Some("en-US"));
        assert_ne!(app.db.get_setting("Design").as_deref(), Some("Dark"), "nicht in der Datenbank");
        // Neue Datenbank mit eigenen Standardwerten: Ansicht bleibt
        app.create_db(&NewDb { name: "B".into(), ..new_db_req("b.rdpdb") }).unwrap();
        assert_eq!((app.look.mode, app.cfg_str("Language").as_str(), app.cfg_bool("ShowStatusStrip")), (ThemeMode::Dark, "en-US", false));
        app.switch_db(0).unwrap();
        assert_eq!((app.look.mode, crate::i18n::lang()), (ThemeMode::Dark, crate::i18n::Lang::En));
        app.shutdown();
        drop(app);
        // Neustart mit Datenbank, dann ohne Datenbank: beide Male dunkel und englisch
        let app = test_app();
        assert_eq!((app.look.mode, app.cfg_str("Language").as_str()), (ThemeMode::Dark, "en-US"));
        drop(app);
        let mut app = test_app_logged_in();
        app.close_db();
        drop(app);
        let mut app = test_app();
        assert!(app.no_db());
        assert_eq!((app.look.mode, app.cfg_str("Language").as_str(), app.cfg_bool("ShowStatusStrip")), (ThemeMode::Dark, "en-US", false));
        // Ohne Datenbank umgestellt: gilt auch danach in der Datenbank
        app.set_look(Choice { mode: ThemeMode::Light, ..app.look });
        app.switch_db(1).unwrap();
        crate::testutil::login(&mut app);
        assert_eq!(app.look.mode, ThemeMode::Light);
        app.set_language("de-DE");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Ein weiterer Start ohne Änderung schreibt `databases.json` nicht neu.
    #[test]
    fn start_saves_registry_only_on_change() {
        let (app, _g) = test_app_with_data_dir();
        drop(app);
        let file = test_dir().join(crate::dbreg::FILE);
        let before = (std::fs::read(&file).unwrap(), std::fs::metadata(&file).unwrap().modified().unwrap());
        std::thread::sleep(std::time::Duration::from_millis(50));
        let app = test_app();
        drop(app);
        let after = (std::fs::read(&file).unwrap(), std::fs::metadata(&file).unwrap().modified().unwrap());
        assert_eq!(before, after);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Umstieg: steht in `databases.json` noch kein Design, gilt einmalig das der aktiven
    /// Datenbank (wer überall dunkel eingestellt hatte, bleibt dunkel).
    #[test]
    fn design_taken_once_from_database() {
        let (app, _g) = test_app_with_data_dir();
        app.db.set_setting("Design", "Dark");
        drop(app);
        // databases.json wie vor der Umstellung: ohne Ansicht-Werte
        let mut reg = crate::dbreg::Registry::load(&test_dir());
        reg.ui.clear();
        reg.save(&test_dir()).unwrap();
        let app = test_app_logged_in();
        assert_eq!(app.look.mode, ThemeMode::Dark);
        assert_eq!(crate::dbreg::Registry::load(&test_dir()).ui.get("Design").map(String::as_str), Some("Dark"));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Mehrmals öffnen und schließen: der Baum bleibt auf den Pixel gleich breit. Er wurde je Start um
    /// die Trennlinie schmaler und die Sitzung daneben um genau so viel breiter.
    #[test]
    fn tree_keeps_its_width_over_restarts() {
        let (app, _g) = test_app_with_data_dir();
        drop(app);
        for width in [305.0, 287.4] {
            let mut app = test_app_logged_in();
            app.tree_width = width;
            app.shutdown();
            drop(app);
            let mut seen = Vec::new();
            for _ in 0..5 {
                let mut app = test_app_logged_in();
                for _ in 0..3 {
                    ui_frame(&mut app, Vec::new());
                }
                seen.push(app.tree_width);
                app.shutdown();
            }
            assert!(seen.iter().all(|w| (w - width).abs() < 0.05), "{width}: {seen:?}");
        }
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Fenster und Baum je Datenbank: nach Schließen und Neustart aus `databases.json`, ohne
    /// Datenbank geänderte landen dort, eine Datenbank bringt ihre eigenen mit.
    #[test]
    fn layout_survives_close_and_restart() {
        let (mut app, _g) = test_app_with_data_dir();
        app.set_cfg("MainToolbar", "False");
        app.tree_width = 287.0;
        app.close_db();
        let reg = crate::dbreg::Registry::load(&test_dir());
        assert_eq!(reg.ui.get("TreeWidth").map(String::as_str), Some("287"));
        assert_eq!(app.cfg_str("MainToolbar"), "False", "in den Platzhalter übernommen");
        // Ohne Datenbank geändert: in die Liste, nicht nur in den Platzhalter
        app.set_cfg("ConnectionTreeState", "DockLeftAutoHide");
        assert_eq!(crate::dbreg::Registry::load(&test_dir()).ui.get("ConnectionTreeState").map(String::as_str), Some("DockLeftAutoHide"));
        drop(app);
        let mut app = test_app();
        assert!(app.no_db());
        assert_eq!(app.cfg_str("MainToolbar"), "False");
        assert_eq!(app.cfg_str("ConnectionTreeState"), "DockLeftAutoHide");
        assert_eq!(app.tree_width, 287.0);
        // Die Datenbank bringt ihre eigenen Werte mit
        app.switch_db(0).unwrap();
        crate::testutil::login(&mut app);
        assert_eq!(app.cfg_str("ConnectionTreeState"), "DockLeft");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Start mit Anmeldung: der Platzhalter zeigt Fenster und Baum wie zuletzt.
    #[test]
    fn login_placeholder_uses_saved_layout() {
        let (mut app, _g) = test_app_with_data_dir();
        app.set_cfg("MainToolbar", "False");
        app.create_db(&new_db_req("ui.rdpdb")).unwrap();
        assert_ne!(app.cfg_str("MainToolbar"), "False", "die Datenbank hat eigene");
        app.set_cfg("ConnectionTreeState", "DockLeftAutoHide");
        app.shutdown();
        drop(app);
        let app = test_app();
        assert!(app.placeholder && app.login.is_some());
        assert_ne!(app.cfg_str("MainToolbar"), "False", "zuletzt aktiv war die Datenbank");
        assert_eq!(app.cfg_str("ConnectionTreeState"), "DockLeftAutoHide");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Start mit Anmeldung, "Andere Datenbank" ohne Auswahl: keine Datenbank geöffnet.
    #[test]
    fn start_login_other_without_choice_has_no_db() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("start.rdpdb")).unwrap();
        drop(app);
        let mut app = test_app(); // Neustart: Anmeldung der Datenbank
        assert!(app.placeholder && app.login.is_some() && !app.no_db());
        app.login_cancel(None).unwrap();
        assert!(app.no_db() && !app.locked && !app.db_ready());
        assert!(crate::dbreg::Registry::load(&test_dir()).closed);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    // ---- Auf diesem PC merken ----------------------------------------------------

    /// Steht für Datenbank `db_id` und Konto `admin` ein Schlüssel in `remember.json`
    /// (`REMOTEJECT_REMEMBER_DIR` aus `testutil::open_app`)?
    fn remembered(db_id: &str) -> bool {
        crate::dbfile::remember::Remembered::load().has(db_id, "admin")
    }

    const BAD_REMEMBERED: [&str; 2] = [
        "Die gespeicherte Anmeldung passt nicht mehr. Bitte mit Kennwort anmelden.",
        "The saved sign-in is no longer valid. Please sign in with your password.",
    ];

    /// Hinweis zum nicht mehr passenden gemerkten Schlüssel, auf Deutsch und Englisch. Die
    /// Sprache gilt für den ganzen Prozess: umgestellt nur unter `TEST_DATA_DIR`.
    #[test]
    fn bad_remembered_texts() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let de = bad_remembered();
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let en = bad_remembered();
        crate::i18n::set_lang(crate::i18n::Lang::De);
        assert_eq!([de, en], BAD_REMEMBERED);
    }

    /// Angelegt mit "Auf diesem PC merken": der Neustart öffnet die Datenbank ohne Anmeldung. Der
    /// Schlüssel liegt nur in `remember.json` außerhalb des Datenordners.
    #[test]
    fn remembered_opens_without_login() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("merk.rdpdb") }).unwrap();
        let id = app.db.file().unwrap().db_id();
        assert!(remembered(&id));
        assert!(!test_dir().join(crate::dbfile::remember::FILE).exists(), "nie im Datenordner");
        drop(app);
        let app = test_app();
        assert!(app.db_ready() && app.login.is_none() && !app.locked, "ohne Anmeldung offen");
        assert_eq!(app.db.file().unwrap().db_id(), id);
        assert!(app.start_done, "Startaktionen gelaufen");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Ohne Merken fragt der Neustart nach dem Kennwort, das Kästchen bleibt abgewählt.
    #[test]
    fn not_remembered_asks() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("nicht.rdpdb")).unwrap();
        assert!(!remembered(&app.db.file().unwrap().db_id()));
        drop(app);
        let app = test_app();
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(!l.remember && l.error.is_none());
        assert!(!app.db_ready());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Ein gemerkter Schlüssel, der nicht passt (anderer PC, Datei ersetzt): Anmeldebildschirm mit
    /// Hinweis, der Eintrag ist weg. Mit dem Kennwort angemeldet ist sie wieder gemerkt.
    #[test]
    fn wrong_remembered_key_asks_and_forgets() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("falsch.rdpdb") }).unwrap();
        let id = app.db.file().unwrap().db_id();
        drop(app);
        let mut r = crate::dbfile::remember::Remembered::load();
        assert!(r.set(&id, "admin", &crate::dbfile::crypto::SecretKey::random()));
        r.save().unwrap();
        let mut app = test_app();
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(BAD_REMEMBERED.contains(&l.error.as_deref().unwrap_or("")), "{:?}", l.error);
        assert!(l.remember, "Kästchen bleibt an");
        assert!(!remembered(&id), "Eintrag gelöscht");
        assert!(app.new_dialogs.is_empty(), "keine Meldung über dem Anmeldebildschirm");
        crate::testutil::login(&mut app);
        assert!(remembered(&id), "nach der Anmeldung wieder gemerkt");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Beschädigte `remember.json`: kein Absturz, nichts gemerkt, Anmeldung ohne Hinweis.
    #[test]
    fn broken_remember_file_is_empty() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("kaputt.rdpdb") }).unwrap();
        drop(app);
        let file = test_dir().join(crate::testutil::REMEMBER_DIR).join(crate::dbfile::remember::FILE);
        assert!(file.is_file());
        std::fs::write(&file, "{kaputt").unwrap();
        let app = test_app();
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(l.error.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Fehlt die Datei oder ist sie gesperrt, bleibt der gemerkte Schlüssel: Meldung, kein
    /// Anmeldebildschirm. Ist sie wieder da, öffnet sie ohne Anmeldung.
    #[test]
    fn missing_file_keeps_remembered() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("weg.rdpdb") }).unwrap();
        let (id, i) = (app.db.file().unwrap().db_id(), app.db_reg.active);
        drop(app);
        let (file, moved) = (test_dir().join("weg.rdpdb"), test_dir().join("weg.bak"));
        std::fs::rename(&file, &moved).unwrap();
        let mut app = test_app();
        assert!(app.no_db() && app.login.is_none(), "Startbildschirm");
        assert_eq!(app.new_dialogs.len(), 1, "Meldung");
        assert!(remembered(&id));
        std::fs::rename(&moved, &file).unwrap();
        // Gesperrt von einem anderen Programm: Meldung, der Schlüssel bleibt
        let other = rusqlite::Connection::open(&file).unwrap();
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert!(app.switch_db(i).is_err());
        assert!(app.no_db() && app.login.is_none());
        assert!(remembered(&id));
        drop(other);
        app.switch_db(i).unwrap();
        assert!(app.db_ready() && app.login.is_none(), "ohne Anmeldung offen");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Anmeldung mit abgewähltem Kästchen löscht den gemerkten Schlüssel.
    #[test]
    fn unticking_forgets() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("ab.rdpdb") }).unwrap();
        let (id, i) = (app.db.file().unwrap().db_id(), app.db_reg.active);
        app.close_db();
        app.begin_login(i);
        let l = app.login.as_mut().expect("Anmeldebildschirm");
        assert!(l.remember, "vorbelegt: gemerkt");
        l.remember = false;
        crate::testutil::login(&mut app);
        assert!(!remembered(&id));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// "Aus Liste entfernen" löscht den gemerkten Schlüssel, auch wenn die Datenbank gerade nicht
    /// angemeldet ist.
    #[test]
    fn forget_db_forgets_remembered() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("a.rdpdb") }).unwrap();
        let a = app.db.file().unwrap().db_id();
        app.create_db(&NewDb { remember: true, ..new_db_req("b.rdpdb") }).unwrap();
        let b = app.db.file().unwrap().db_id();
        app.switch_db(0).unwrap();
        // b abgemeldet wie nach einem Neustart, a bleibt angemeldet geparkt
        app.parked.remove(&2);
        assert!(remembered(&a) && remembered(&b));
        assert!(app.forget_db(2));
        assert!(!remembered(&b) && remembered(&a));
        assert!(app.forget_db(1));
        assert!(!remembered(&a));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// "Aus Liste entfernen" ohne die Datei: die in der Liste vermerkte Kennung genügt.
    #[test]
    fn forget_db_without_file_forgets_remembered() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("fort.rdpdb") }).unwrap();
        let id = app.db.file().unwrap().db_id();
        app.switch_db(0).unwrap();
        // abgemeldet, dann ist die Datei weg
        app.parked.remove(&1);
        std::fs::remove_file(test_dir().join("fort.rdpdb")).unwrap();
        assert!(remembered(&id));
        assert!(app.forget_db(1));
        assert!(!remembered(&id));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Datei getauscht (andere Kennung am selben Pfad): Anmeldebildschirm mit Hinweis, der alte
    /// gemerkte Schlüssel ist weg, die Liste vermerkt keinen mehr.
    #[test]
    fn swapped_file_asks_and_forgets() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("tausch.rdpdb") }).unwrap();
        let (old, i) = (app.db.file().unwrap().db_id(), app.db_reg.active);
        drop(app);
        assert_eq!(crate::dbreg::Registry::load(&test_dir()).list[i].remembered_id.as_deref(), Some(old.as_str()));
        let other = test_dir().join("anders.rdpdb");
        let login = crate::dbfile::file::Login { password: "pw-test-1".into(), keyfile: None, ..Default::default() };
        drop(crate::dbfile::file::DbFile::create(&other, "Anders", "admin", "Admin", &login, crate::dbfile::crypto::KdfParams::minimum()).unwrap());
        std::fs::copy(&other, test_dir().join("tausch.rdpdb")).unwrap();
        let app = test_app();
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(BAD_REMEMBERED.contains(&l.error.as_deref().unwrap_or("")), "{:?}", l.error);
        assert!(l.remember);
        assert!(!remembered(&old), "alter Eintrag gelöscht");
        assert!(app.db_reg.list[i].remembered_id.is_none());
        assert!(crate::dbreg::Registry::load(&test_dir()).list[i].remembered_id.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gemerkter Schlüssel passt, die Datei lehnt aber ab (Konto gesperrt, Prüfwert falsch):
    /// Anmeldebildschirm mit der Meldung statt Startbildschirm, der Schlüssel bleibt.
    #[test]
    fn remembered_but_refused_shows_login() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("aus.rdpdb") }).unwrap();
        let (id, i) = (app.db.file().unwrap().db_id(), app.db_reg.active);
        drop(app);
        let file = test_dir().join("aus.rdpdb");
        rusqlite::Connection::open(&file).unwrap().execute("UPDATE users SET active=0", []).unwrap();
        let mut app = test_app();
        assert!(app.new_dialogs.is_empty(), "keine Meldung über dem Startbildschirm");
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(l.error.as_deref().is_some_and(|e| e.contains("gesperrt")), "{:?}", l.error);
        assert!(remembered(&id), "Schlüssel bleibt");
        assert_eq!(app.db_reg.list[i].remembered_id.as_deref(), Some(id.as_str()));
        // Prüfwert des Datenbankschlüssels passt nicht: beim Umschalten ebenso
        rusqlite::Connection::open(&file).unwrap().execute_batch("UPDATE users SET active=1; UPDATE meta SET value='x' WHERE key='key_check'").unwrap();
        app.login_cancel(None).unwrap();
        assert!(app.switch_db(i).is_ok());
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(l.error.as_deref().is_some_and(|e| e.contains("passt nicht zur Datei")), "{:?}", l.error);
        assert!(remembered(&id));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    // ---- Sperren -----------------------------------------------------------------

    /// Eingabe am Sperrbildschirm ohne Schlüsseldatei
    fn pw(s: &str) -> crate::dbfile::file::Login {
        crate::dbfile::file::Login { password: s.into(), keyfile: None, ..Default::default() }
    }

    /// Sperren verlangt das Kennwort auch bei einer gemerkten Datenbank und steht sofort in
    /// `databases.json`.
    #[test]
    fn lock_needs_password_even_if_remembered() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("merk.rdpdb") }).unwrap();
        assert!(remembered(&app.db.file().unwrap().db_id()));
        app.lock();
        assert!(app.locked && app.login.is_none() && !app.db_ready());
        assert!(app.db_reg.locked.is_some() && crate::dbreg::Registry::load(&test_dir()).locked.is_some(), "gespeichert");
        assert!(!app.unlock(&pw("falsch")) && app.locked && !app.db_ready());
        assert!(app.db_reg.locked.is_some(), "falsches Kennwort löscht nichts");
        assert!(app.unlock(&pw("pw-test-1")) && !app.locked && app.db_ready());
        assert!(app.db_reg.locked.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gesperrt abgeschossen, gemerkt: der Neustart öffnet die Datenbank nicht mit dem gemerkten
    /// Schlüssel, sondern zeigt die Anmeldung (Kästchen an), ohne Daten und ohne Startaktionen.
    /// Erst das richtige Kennwort löscht `locked` in `databases.json`.
    #[test]
    fn locked_survives_restart() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("neustart.rdpdb") }).unwrap();
        let (id, i) = (app.db.file().unwrap().db_id(), app.db_reg.active);
        app.lock();
        drop(app); // ohne shutdown, wie abgeschossen
        let mut app = test_app();
        assert!(app.db_reg.locked.is_some() && !app.db_ready());
        assert!(app.placeholder && app.db.file().is_none(), "nicht geöffnet");
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(l.index == i && l.remember && l.error.is_none());
        assert!(app.folders.is_empty() && !app.start_done, "nichts geladen, keine Startaktionen");
        assert!(!remembered(&id), "der Schlüssel ist bis zur Anmeldung aus remember.json");
        assert_eq!(app.db_reg.list[i].remembered_id.as_deref(), Some(id.as_str()), "die Liste weiß, dass sie gemerkt war");
        app.login.as_mut().unwrap().password = "falsch".into();
        app.login_submit_blocking();
        assert!(app.login.as_ref().unwrap().error.is_some() && crate::dbreg::Registry::load(&test_dir()).locked.is_some());
        crate::testutil::login(&mut app);
        assert!(app.db_ready() && !app.folders.is_empty() && app.start_done);
        assert!(crate::dbreg::Registry::load(&test_dir()).locked.is_none());
        assert!(remembered(&id), "nach der Anmeldung wieder gemerkt");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Sperren nimmt den Schlüssel einer gemerkten Datenbank aus `remember.json`, erst das
    /// richtige Kennwort trägt ihn wieder ein. Eine nicht gemerkte bleibt es auch nach dem
    /// Entsperren.
    #[test]
    fn lock_takes_remembered_key_until_unlock() {
        let (mut app, _g) = test_app_with_data_dir();
        let test_id = app.db.file().unwrap().db_id();
        app.create_db(&NewDb { remember: true, ..new_db_req("merk.rdpdb") }).unwrap();
        let (id, i) = (app.db.file().unwrap().db_id(), app.db_reg.active);
        assert!(remembered(&id));
        app.lock();
        assert!(!remembered(&id), "beim Sperren aus remember.json");
        assert_eq!(app.db_reg.list[i].remembered_id.as_deref(), Some(id.as_str()));
        assert!(!app.unlock(&pw("falsch")) && !remembered(&id));
        assert!(app.unlock(&pw("pw-test-1")) && remembered(&id), "entsperrt wieder gemerkt");
        app.switch_db(0).unwrap();
        app.lock();
        assert!(app.unlock(&pw(crate::testutil::PASSWORD)));
        assert!(!remembered(&test_id), "nicht gemerkt bleibt nicht gemerkt");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gesperrt abgeschossen, danach `locked` von Hand aus `databases.json` gelöscht: der Neustart
    /// öffnet die gemerkte Datenbank trotzdem nicht ohne Kennwort.
    #[test]
    fn locked_restart_without_locked_entry_asks() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("hand.rdpdb") }).unwrap();
        let (id, i) = (app.db.file().unwrap().db_id(), app.db_reg.active);
        app.lock();
        drop(app); // ohne shutdown, wie abgeschossen
        let mut reg = crate::dbreg::Registry::load(&test_dir());
        assert!(reg.locked.take().is_some());
        reg.save(&test_dir()).unwrap();
        let mut app = test_app();
        assert!(app.db_reg.locked.is_none());
        let l = app.login.as_ref().expect("Anmeldung statt automatisch offen");
        // Ohne Sperre und ohne Schlüssel an diesem PC sagt `remembered_id` allein nichts
        assert!(l.index == i && !l.remember, "Kästchen aus");
        assert!(app.placeholder && app.db.file().is_none() && !app.db_ready());
        crate::testutil::login(&mut app);
        assert!(app.db_ready() && !remembered(&id));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// `remembered_id` wandert mit `databases.json` auf andere PCs, `remember.json` nicht. Ohne
    /// Schlüssel an diesem PC ist "Auf diesem PC merken" deshalb nur vorbelegt, wenn die Sperre
    /// genau diesen Eintrag nennt (Schlüssel beim Sperren weggenommen).
    #[test]
    fn remembered_elsewhere_not_preticked() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("woanders.rdpdb") }).unwrap();
        let (id, i) = (app.db.file().unwrap().db_id(), app.db_reg.active);
        app.shutdown();
        drop(app);
        // Wie auf einem anderen PC: die Liste kennt die Kennung, remember.json nicht
        let mut r = crate::dbfile::remember::Remembered::load();
        assert!(r.remove(&id, "admin"));
        r.save().unwrap();
        let app = test_app();
        assert_eq!(app.db_reg.list[i].remembered_id.as_deref(), Some(id.as_str()));
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(l.index == i && !l.remember, "nicht vorbelegt");
        drop(app);
        // Dieselbe Lage, aber die Sperre nennt den Eintrag: vorbelegt
        let mut reg = crate::dbreg::Registry::load(&test_dir());
        reg.locked = Some(crate::dbreg::Locked { db_id: id.clone(), path: reg.list[i].path.clone() });
        reg.save(&test_dir()).unwrap();
        let app = test_app();
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(l.index == i && l.remember, "gesperrt hier: vorbelegt");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Lässt sich `remember.json` beim Sperren nicht schreiben, steht das im Logbuch.
    #[test]
    fn lock_logs_failed_remember_write() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("nichtschreibbar.rdpdb") }).unwrap();
        // Ein Ordner, wo `Remembered::save` seine Zwischendatei schreibt
        let tmp = test_dir().join(crate::testutil::REMEMBER_DIR).join(format!("{}.tmp", crate::dbfile::remember::FILE));
        std::fs::create_dir_all(&tmp).unwrap();
        app.lock();
        assert!(app.status.contains("(Warning)") && app.status.contains("remember.json"), "{}", app.status);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gesperrt beendet: auf der Anmeldung beim Start (die gesperrte ist nicht offen) geht es zu
    /// einer anderen Datenbank, aber auch eine gemerkte verlangt dann das Kennwort. Die Anmeldung
    /// dort öffnet sie, die Sperre der ersten bleibt.
    #[test]
    fn locked_restart_login_can_switch_without_auto_open() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("andere.rdpdb") }).unwrap();
        app.switch_db(0).unwrap();
        app.lock();
        app.shutdown();
        drop(app);
        let mut app = test_app();
        assert!(app.login.is_some() && app.placeholder && !app.db_ready());
        app.login_cancel(Some(1)).unwrap();
        let l = app.login.as_ref().expect("Anmeldebildschirm der anderen, nicht automatisch offen");
        assert!(l.index == 1 && l.remember);
        assert!(app.placeholder && app.db_reg.locked.is_some());
        crate::testutil::login(&mut app);
        assert!(app.db_ready() && app.db_reg.active == 1 && app.db_reg.locked.is_some());
        assert!(crate::dbreg::Registry::load(&test_dir()).locked.is_some());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gesperrt führt kein Weg in eine andere Datenbank: Umschalten (Menü, Startbildschirm),
    /// Datei öffnen, neu anlegen, aus der Liste nehmen, "Andere Datenbank". Die Sperre bleibt.
    #[test]
    fn no_switch_while_locked() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("merk.rdpdb") }).unwrap();
        app.switch_db(0).unwrap();
        app.parked.clear(); // abgemeldet: zurück ginge es über den gemerkten Schlüssel
        app.lock();
        assert!(app.switch_db(1).is_err());
        assert!(app.open_db_file(&test_dir().join("merk.rdpdb")).is_err());
        let fremd = test_dir().join("fremd.rdpdb");
        drop(crate::dbfile::file::DbFile::create(&fremd, "Fremd", "admin", "Admin", &pw("pw-test-1"), crate::dbfile::crypto::KdfParams::minimum()).unwrap());
        assert!(app.open_db_file(&fremd).is_err());
        assert_eq!(app.db_reg.list.len(), 2, "nicht in die Liste");
        assert!(app.create_db(&new_db_req("neu.rdpdb")).is_err());
        assert!(!app.forget_db(1));
        assert!(app.login_cancel(None).is_err());
        assert!(!app.can_open_db());
        assert!(app.locked && app.db_reg.locked.is_some() && app.login.is_none() && !app.db_ready());
        assert_eq!((app.db_reg.active, app.db_name().as_str()), (0, "Test"));
        assert!(app.unlock(&pw("pw-test-1")));
        app.switch_db(1).unwrap();
        assert!(app.db_ready() && app.db_reg.active == 1, "entsperrt wieder frei");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gesperrt beendet, beim Start fehlt die Datei: Startbildschirm, weiter gesperrt, aber kein
    /// Gefängnis. Eine andere gemerkte Datenbank öffnet nicht automatisch, sondern mit Anmeldung;
    /// die Sperre bleibt dabei. "Aus Liste entfernen" der gesperrten hebt sie auf.
    #[test]
    fn locked_start_missing_file_stays_locked() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("a.rdpdb") }).unwrap();
        app.create_db(&NewDb { remember: true, ..new_db_req("b.rdpdb") }).unwrap();
        let b = app.db_reg.active;
        app.lock();
        app.shutdown();
        drop(app);
        std::fs::rename(test_dir().join("b.rdpdb"), test_dir().join("b.bak")).unwrap();
        let mut app = test_app();
        assert!(app.no_db() && app.db_reg.locked.is_some() && app.can_open_db(), "Startbildschirm");
        app.switch_db(1).unwrap();
        let l = app.login.as_ref().expect("Anmeldung statt automatisch offen");
        assert!(l.index == 1 && l.remember);
        assert!(app.db.file().is_none());
        crate::testutil::login(&mut app);
        assert!(app.db_ready() && app.db_reg.active == 1 && app.db_reg.locked.is_some(), "die Sperre von b bleibt");
        assert!(app.forget_db(b), "b ist nicht offen: entfernen geht");
        assert!(app.db_reg.locked.is_none() && crate::dbreg::Registry::load(&test_dir()).locked.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gesperrt beendet, gemerkt, das Konto inzwischen gesperrt: die Anmeldung meldet das und
    /// führt zu keiner Datenbank. Dort lässt sich die gesperrte aus der Liste nehmen (hebt die
    /// Sperre auf), eine andere öffnet mit Kennwort.
    #[test]
    fn locked_refused_login_offers_no_db() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("aus.rdpdb") }).unwrap();
        let i = app.db_reg.active;
        app.lock();
        app.shutdown();
        drop(app);
        rusqlite::Connection::open(test_dir().join("aus.rdpdb")).unwrap().execute("UPDATE users SET active=0", []).unwrap();
        let mut app = test_app();
        app.login.as_mut().expect("Anmeldebildschirm").password = "pw-test-1".into();
        app.login_submit_blocking();
        let l = app.login.as_ref().unwrap();
        assert!(l.error.as_deref().is_some_and(|e| e.contains("gesperrt")), "{:?}", l.error);
        app.login_cancel(None).unwrap();
        assert!(app.no_db() && app.db_reg.locked.is_some(), "Keine Datenbank öffnen: Startbildschirm");
        assert!(app.forget_db(i) && app.db_reg.locked.is_none(), "entfernt: Sperre weg");
        app.switch_db(0).unwrap();
        crate::testutil::login(&mut app);
        assert!(app.db_ready() && app.db_name() == "Test" && app.db_reg.locked.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gesperrt beendet, vom Startbildschirm eine neue Datenbank angelegt: die neue ist offen, die
    /// Sperre der alten bleibt.
    #[test]
    fn locked_start_new_db_keeps_lock() {
        let (mut app, _g) = test_app_with_data_dir();
        app.lock();
        app.shutdown();
        drop(app);
        let mut app = test_app();
        app.login_cancel(None).unwrap();
        assert!(app.no_db() && app.db_reg.locked.is_some());
        app.create_db(&new_db_req("frisch.rdpdb")).unwrap();
        assert!(app.db_ready() && app.db_reg.locked.is_some());
        assert!(crate::dbreg::Registry::load(&test_dir()).locked.is_some());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gesperrt beendet, vom Startbildschirm die Datei der gesperrten Datenbank durch eine neue
    /// ersetzt: die alte Datenbank gibt es nicht mehr, ihre Sperre auch nicht.
    #[test]
    fn overwrite_locked_db_clears_lock() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("alt.rdpdb")).unwrap();
        app.lock();
        app.shutdown();
        drop(app);
        let mut app = test_app();
        app.login_cancel(None).unwrap();
        assert!(app.no_db() && app.db_reg.locked.is_some());
        app.create_db(&NewDb { overwrite: true, ..new_db_req("alt.rdpdb") }).unwrap();
        assert!(app.db_ready() && app.db_reg.locked.is_none());
        assert!(crate::dbreg::Registry::load(&test_dir()).locked.is_none(), "gespeichert");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Die Sperre gehört zu genau einer Datenbank. Anmelden an einer anderen (mit deren Kennwort)
    /// öffnet diese, Sperren und Entsperren dort löscht nichts; bis zur Anmeldung an der gesperrten
    /// öffnet keine mit dem gemerkten Schlüssel. Danach wieder beide.
    #[test]
    fn locked_only_cleared_by_that_db() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("a.rdpdb") }).unwrap();
        let (a, a_id) = (app.db_reg.active, app.db.file().unwrap().db_id());
        app.create_db(&NewDb { remember: true, password: "pwb-test-1".into(), ..new_db_req("b.rdpdb") }).unwrap();
        let b = app.db_reg.active;
        app.switch_db(a).unwrap();
        app.lock();
        assert_eq!(app.db_reg.locked.as_ref().map(|l| l.db_id.as_str()), Some(a_id.as_str()));
        drop(app);
        // Neustart: a nicht automatisch, Anmeldung an b mit dessen Kennwort
        let mut app = test_app();
        assert!(app.login.as_ref().is_some_and(|l| l.index == a) && app.placeholder);
        app.login_cancel(Some(b)).unwrap();
        assert!(app.login.as_ref().is_some_and(|l| l.index == b), "b nicht automatisch");
        app.login.as_mut().unwrap().password = "pwb-test-1".into();
        app.login_submit_blocking();
        assert!(app.db_ready() && app.db_reg.active == b);
        assert!(app.db_reg.locked.is_some() && crate::dbreg::Registry::load(&test_dir()).locked.is_some(), "Sperre von a bleibt");
        // b sperren und entsperren löscht die Sperre von a nicht
        app.lock();
        assert!(app.unlock(&pw("pwb-test-1")) && app.db_ready());
        assert_eq!(app.db_reg.locked.as_ref().map(|l| l.db_id.as_str()), Some(a_id.as_str()));
        drop(app);
        // Neustart: weder b (zuletzt aktiv) noch a automatisch
        let mut app = test_app();
        assert!(app.login.as_ref().is_some_and(|l| l.index == b) && app.placeholder, "b nicht automatisch");
        app.login_cancel(Some(a)).unwrap();
        assert!(app.login.as_ref().is_some_and(|l| l.index == a), "a nicht automatisch");
        crate::testutil::login(&mut app);
        assert!(app.db_ready() && app.db_reg.locked.is_none() && crate::dbreg::Registry::load(&test_dir()).locked.is_none());
        drop(app);
        // Neustart: a und b wieder ohne Anmeldung
        let mut app = test_app();
        assert!(app.db_ready() && app.db_reg.active == a && app.login.is_none());
        app.switch_db(b).unwrap();
        assert!(app.db_ready() && app.db_reg.active == b && app.login.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gesperrt beendet, die Datei der gesperrten fehlt: "Aus Liste entfernen" hebt die Sperre auf,
    /// danach öffnet eine andere gemerkte wieder ohne Anmeldung.
    #[test]
    fn forget_locked_entry_clears_lock() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("a.rdpdb") }).unwrap();
        let a = app.db_reg.active;
        app.create_db(&NewDb { remember: true, ..new_db_req("b.rdpdb") }).unwrap();
        app.switch_db(a).unwrap();
        app.lock();
        app.shutdown();
        drop(app);
        std::fs::remove_file(test_dir().join("a.rdpdb")).unwrap();
        let mut app = test_app();
        assert!(app.no_db() && app.db_reg.locked.is_some());
        assert!(app.forget_db(a));
        assert!(app.db_reg.locked.is_none() && crate::dbreg::Registry::load(&test_dir()).locked.is_none());
        let b = app.db_reg.list.iter().position(|e| e.path.ends_with("b.rdpdb")).unwrap();
        app.switch_db(b).unwrap();
        assert!(app.db_ready() && app.login.is_none(), "gemerkt wieder ohne Anmeldung");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Leerlauf während der Anmeldung an einer anderen Datenbank: die Sperre greift, bricht die
    /// Anmeldung ab und sperrt die offene ("Andere Datenbank" holte sie sonst ohne Kennwort zurück).
    #[test]
    fn idle_lock_during_login_locks_current() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("leer.rdpdb")).unwrap();
        app.switch_db(0).unwrap();
        app.parked.clear();
        app.set_cfg("AutoIdleLock", "True");
        app.switch_db(1).unwrap();
        assert!(app.login.is_some() && !app.placeholder);
        assert!(!idle_lock(&mut app, 10), "noch nicht lange genug");
        assert!(idle_lock(&mut app, 24 * 3600));
        assert!(app.login.is_none() && app.locked && app.db_reg.locked.is_some() && app.db_reg.active == 0);
        assert!(app.login_cancel(None).is_err() && app.locked);
        assert!(!idle_lock(&mut app, 24 * 3600), "gesperrt nichts mehr zu sperren");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Sperren während der Anmeldung an einer anderen Datenbank bricht diese ab und sperrt die
    /// offene. Ohne offene Datenbank (Anmeldung beim Start) sperrt es nichts.
    #[test]
    fn lock_during_login_locks_current() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&new_db_req("login.rdpdb")).unwrap();
        app.switch_db(0).unwrap();
        app.parked.clear();
        app.switch_db(1).unwrap();
        assert!(app.login.is_some() && !app.placeholder);
        app.lock();
        assert!(app.login.is_none() && app.locked && app.db_reg.locked.is_some() && app.db_reg.active == 0);
        assert!(app.unlock(&pw("pw-test-1")) && app.db_ready() && app.db_name() == "Test");
        drop(app);
        let mut app = test_app();
        assert!(app.login.is_some() && app.placeholder);
        app.lock();
        assert!(app.db_reg.locked.is_none() && app.login.is_some());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    // ---- Datenbanken auf dem Server ----------------------------------------------

    /// Leerer Testordner als Datenordner (wie `open_app`, aber ohne Datei-Datenbank), darin unter
    /// `server\` ein Server im selben Prozess mit der Datenbank `team`. Das Programm startet ohne
    /// Datenbank, die Server-Datenbank steht als Eintrag 0 in der Liste.
    pub(crate) fn server_app(tls: bool) -> (App, crate::testutil::TestServer, std::sync::MutexGuard<'static, ()>) {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("server")).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &dir);
        std::env::set_var("REMOTEJECT_REMEMBER_DIR", dir.join(crate::testutil::REMEMBER_DIR));
        let srv = crate::testutil::TestServer::start(&dir.join("server"), tls);
        let mut app = test_app();
        assert!(app.no_db());
        assert_eq!(app.db_reg.add_server(&srv.url(), crate::testutil::SERVER_DB, crate::testutil::USER), 0);
        app.save_reg();
        (app, srv, g)
    }

    /// Ganz am Server: gelöscht und bereinigt, dann aus der vom Server aufgehobenen Fassung
    /// zurückgeholt. Der Server nimmt es als gewöhnliche Änderung an.
    #[test]
    fn brings_back_from_server_version() {
        use crate::oldstate::{compare, restore, Key, Kind, OldState, Why};
        let (mut app, _srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        let wait = std::time::Duration::from_secs(30);
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        (c.name, c.target) = ("DC-01".into(), "dc.example.invalid".into());
        assert!(app.save_conn(c.clone()));
        app.delete_node(&Node::Conn(c.id.clone()));
        app.db.purge_deleted().unwrap();
        app.reload_all();
        assert!(app.conn(&c.id).is_none());
        let ctx = app.ctx.clone();
        let list = app.db.remote().unwrap().versions(&ctx).recv_timeout(wait).unwrap().unwrap().expect("Server kennt die Abfrage");
        // Neueste zuerst: der Stand mit der Verbindung im Papierkorb, davor der mit der Verbindung
        assert!(list.len() >= 3 && list.windows(2).all(|w| w[0].at >= w[1].at), "{list:?}");
        let copy = crate::backup::temp_file("server-fassung");
        app.db.remote().unwrap().fetch_version(&ctx, &list[1].id, &copy.0).recv_timeout(wait).unwrap().unwrap();
        let user = app.db.file().unwrap().me().username;
        let old = OldState::load(&copy.0, &user, &Key::Kek(app.kek.clone().unwrap())).unwrap();
        assert_eq!(compare(&app, &old).iter().map(|i| (i.name.as_str(), i.why.clone())).collect::<Vec<_>>(), [("DC-01", Why::Gone)]);
        restore(&mut app, &old, &[(Kind::Conn, c.id.clone())]).unwrap();
        app.reload_all();
        assert_eq!(app.conn(&c.id).map(|x| (x.target.as_str(), x.deleted)), Some(("dc.example.invalid", false)));
        assert!(app.db.remote().unwrap().fetch_version(&ctx, "gibt-es-nicht", &copy.0).recv_timeout(wait).unwrap().is_err());
    }

    /// Eintrag `i` öffnen und am Anmeldebildschirm mit dem Kennwort anmelden.
    pub(crate) fn server_login(app: &mut App, i: usize, remember: bool) {
        app.open_server_entry(i);
        let l = app.login.as_mut().expect("Anmeldebildschirm");
        l.password = crate::testutil::PASSWORD.into();
        l.remember = remember;
        app.login_submit_blocking();
        assert!(app.db_ready(), "angemeldet: {:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        crate::testutil::settle(app);
    }

    /// Datenbank prüfen bei einer Datenbank auf dem Server: geprüft wird die lokale Kopie (die
    /// Adresse ließ sich nie als Datei öffnen), die Anzeige nennt die Adresse.
    #[test]
    fn check_database_on_server() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        let (found, rows) = crate::dialogs::dbtool::tests::run(&mut app);
        assert_eq!(found, 0, "{rows:?}");
        assert!(rows.iter().any(|(_, _, s)| s.contains(&srv.url())), "{rows:?}");
        assert!(rows.iter().any(|(_, _, s)| s == t("Integritätsprüfung: ok", "Integrity check: ok")), "{rows:?}");
    }

    pub(crate) fn named(name: &str) -> Connection {
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = name.into();
        c
    }

    fn has_conn(app: &App, name: &str) -> bool {
        app.conns.iter().any(|c| c.name == name && !c.deleted)
    }

    fn is_offline(app: &App) -> bool {
        app.db.remote().is_some_and(|r| r.offline())
    }

    /// Fragt den Server ab, bis `done` gilt (höchstens 30 s).
    fn poll_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let t0 = Instant::now();
        app.poll_remote(true);
        while !done(app) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "Abfrage kommt nicht an");
            std::thread::sleep(std::time::Duration::from_millis(20));
            app.poll_remote(false);
        }
    }

    /// Anmeldung an einer Server-Datenbank wie bei einer Datei: falsches Kennwort bleibt auf dem
    /// Anmeldebildschirm, mit dem richtigen sind die Daten vom Server da und der Eintrag gemerkt.
    #[test]
    fn open_server_db_with_password() {
        let (mut app, srv, _g) = server_app(false);
        srv.add_connection("DC01");
        app.open_server_entry(0);
        assert!(app.locked && app.login.is_some() && app.login_pending.is_none() && !app.db_ready());
        assert!(app.login.as_ref().unwrap().remember, "beim ersten Mal vorbelegt wie bei einer neuen Datei");
        app.login.as_mut().unwrap().password = "falsch".into();
        app.login_submit_blocking();
        assert_eq!(app.login.as_ref().unwrap().error, Some(Fault::from(Kind::BadLogin).text));
        assert!(!app.db_ready() && app.placeholder);
        let l = app.login.as_mut().unwrap();
        l.password = crate::testutil::PASSWORD.into();
        l.remember = true;
        app.login_submit_blocking();
        assert!(app.db_ready() && app.login.is_none(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert!(app.db.remote().is_some() && !is_offline(&app));
        assert!(has_conn(&app, "DC01"), "Daten vom Server");
        assert!(app.start_done);
        let id = app.db.file().unwrap().db_id();
        assert!(remembered(&id));
        assert!(app.db.file().unwrap().path().starts_with(test_dir().join("cache")), "Cache-Kopie im Datenordner");
        let reg = crate::dbreg::Registry::load(&test_dir());
        assert!(reg.list[0].is_server() && !reg.closed);
        assert_eq!(reg.list[0].remembered_id.as_deref(), Some(id.as_str()));
        assert!(!window_title(&app).contains("nur lesend"));
        // Geschrieben wird über den Server
        app.save_conn(named("Neu"));
        assert!(app.new_dialogs.is_empty() && has_conn(&app, "Neu"));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gemerkt: der Neustart verbindet im Hintergrund (Anmeldebildschirm mit gesperrter Eingabe)
    /// und öffnet ohne Kennwort.
    #[test]
    fn remembered_server_db_opens_without_login() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, true);
        let id = app.db.file().unwrap().db_id();
        drop(app);
        let mut app = test_app();
        assert!(app.login.is_some() && app.login_pending.is_some(), "verbindet im Hintergrund");
        assert!(!app.db_ready());
        crate::testutil::wait_login(&mut app);
        assert!(app.db_ready() && app.login.is_none(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert_eq!(app.db.file().unwrap().db_id(), id);
        assert!(!is_offline(&app) && app.start_done);
        assert!(remembered(&id));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Review Focus 4: gemerkt, Server beim Start aus. Öffnet ohne Anmeldebildschirm nur lesend
    /// aus der Cache-Kopie, Fenstertitel sagt es, Schreiben wird abgelehnt. Kommt der Server
    /// zurück, ist die Datenbank ohne Neustart wieder schreibbar.
    #[test]
    fn remembered_server_db_offline_opens_read_only() {
        let (mut app, mut srv, _g) = server_app(false);
        srv.add_connection("DC01");
        server_login(&mut app, 0, true);
        drop(app);
        srv.stop();
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(app.db_ready() && app.login.is_none(), "ohne Anmeldebildschirm: {:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert!(is_offline(&app));
        assert!(window_title(&app).contains("nur lesend"), "{}", window_title(&app));
        assert!(has_conn(&app, "DC01"));
        assert_eq!(app.db.save_connection(&named("Neu")).unwrap_err(), Fault::from(Kind::ReadOnly));
        app.save_conn(named("Neu"));
        assert!(!has_conn(&app, "Neu") && app.new_dialogs.len() == 1, "Meldung, nichts gespeichert");
        app.new_dialogs.clear();
        srv.restart();
        poll_until(&mut app, |a| !is_offline(a));
        assert!(!window_title(&app).contains("nur lesend"));
        app.save_conn(named("Neu"));
        assert!(app.new_dialogs.is_empty() && has_conn(&app, "Neu"));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Sperren nimmt den gemerkten Schlüssel aus `remember.json`, Entsperren mit Kennwort setzt
    /// ihn zurück, geprüft an der Cache-Kopie wie bei einer Datei.
    #[test]
    fn server_db_lock_and_unlock() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, true);
        let id = app.db.file().unwrap().db_id();
        assert!(remembered(&id));
        app.lock();
        assert!(app.locked && !app.db_ready() && !remembered(&id));
        assert!(app.db_reg.locked.as_ref().is_some_and(|l| l.db_id == id));
        assert!(!app.unlock(&pw("falsch")) && app.locked);
        assert!(app.unlock(&pw(crate::testutil::PASSWORD)) && app.db_ready());
        assert!(remembered(&id) && app.db_reg.locked.is_none());
        // Gesperrt abgeschossen: der Neustart verlangt das Kennwort, das Kästchen ist an
        app.lock();
        drop(app);
        let mut app = test_app();
        assert!(app.login_pending.is_none() && app.login.as_ref().is_some_and(|l| l.remember && l.error.is_none()));
        crate::testutil::login(&mut app);
        assert!(remembered(&id) && app.db_reg.locked.is_none() && app.db.remote().is_some());
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// "Aus Liste entfernen" löscht Cache-Kopie und Rückspiel-Stand samt gemerktem Schlüssel, auch
    /// wenn die Datenbank angemeldet geparkt ist.
    #[test]
    fn forget_server_db_removes_cache() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, true);
        let id = app.db.file().unwrap().db_id();
        let (cache, stand) = (crate::server::remote::cache_path(&test_dir(), &srv.url()), crate::server::remote::stand_path(&test_dir(), &srv.url()));
        assert!(cache.is_file() && stand.is_file());
        // Eine zweite Datenbank parkt die Server-Datenbank angemeldet
        app.create_db(&new_db_req("zwei.rdpdb")).unwrap();
        assert!(app.parked.contains_key(&0));
        assert!(app.forget_db(0));
        assert!(!cache.exists() && !stand.exists(), "Cache-Kopie und Stand weg");
        assert!(!remembered(&id) && app.parked.is_empty());
        assert_eq!(app.db_reg.list.len(), 1);
        assert!(!crate::dbreg::Registry::load(&test_dir()).list.iter().any(|e| e.is_server()));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Wiederherstellen lehnt bei einer Server-Datenbank ab und ersetzt nichts; das Backup (Zip
    /// der Cache-Kopie) geht.
    #[test]
    fn restore_refused_for_server_db() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        app.save_conn(named("Eins"));
        let zip = test_dir().join("sicherung.zip");
        crate::backup::write_backup(&app, &zip).unwrap();
        assert!(zip.is_file());
        let cache = app.db.file().unwrap().path().to_path_buf();
        let before = std::fs::read(&cache).unwrap();
        assert_eq!(crate::backup::restore_kind(&app, &zip).unwrap(), crate::backup::RestoreKind::Replace);
        let err = crate::backup::restore_backup(&mut app, &zip).unwrap_err();
        assert!(err.contains("Server"), "{err}");
        assert!(app.db_ready() && app.db.remote().is_some() && has_conn(&app, "Eins"));
        assert_eq!(std::fs::read(&cache).unwrap(), before, "Cache-Kopie unverändert");
        assert!(!with_suffix(&cache, ".before-restore").exists());
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Erneutes Anmelden an einer Server-Datenbank, die noch angemeldet geparkt ist: die alte
    /// Verbindung zur Cache-Kopie geht vorher zu, sonst ließe sich die neue Kopie unter Windows
    /// nicht an ihren Platz umbenennen.
    #[test]
    fn relogin_drops_parked_server_store() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        app.create_db(&new_db_req("zwei.rdpdb")).unwrap();
        assert!(app.parked.contains_key(&0));
        app.begin_login(0);
        let l = app.login.as_mut().unwrap();
        l.password = crate::testutil::PASSWORD.into();
        app.login_submit_blocking();
        assert!(app.db_ready() && app.db_reg.active == 0 && app.db.remote().is_some(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert!(!app.parked.contains_key(&0));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Abfragen: ein neuer Stand von einem anderen PC lädt die Ansicht neu; liefert der Server
    /// einen älteren Stand (Rückspiel), geht die Datenbank zu, mit Meldung.
    #[test]
    fn server_poll_changed_and_lost() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        srv.add_connection("Von B");
        poll_until(&mut app, |a| has_conn(a, "Von B"));
        app.save_conn(named("Eins"));
        let old = test_dir().join("alt.rdpdb");
        std::fs::copy(srv.srv_file(), &old).unwrap();
        app.save_conn(named("Zwei"));
        std::fs::copy(&old, srv.srv_file()).unwrap();
        std::fs::write(srv.dir.join("srv").join(format!("{}.rev", crate::testutil::SERVER_DB)), "alt").unwrap();
        app.new_dialogs.clear();
        poll_until(&mut app, |a| a.placeholder);
        assert!(app.no_db() && app.db.remote().is_none(), "Datenbank zu");
        assert_eq!(app.new_dialogs.len(), 1, "Meldung");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Favoriten wandern über den Server: ein anderer PC desselben Kontos fügt einen hinzu, die
    /// nächste Abfrage bringt ihn in den Baum. Ist der Server weg (nur lesend), ist der Menüpunkt
    /// mit dem Grund ausgegraut und Ändern scheitert mit Meldung.
    #[test]
    fn favorite_from_other_pc_and_offline() {
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        let c = named("Fav");
        app.save_conn(c.clone());
        assert!(app.favorites.is_empty() && app.favorite_refusal().is_none());
        let data = srv.dir.join("pc-zwei");
        let login = crate::dbfile::file::Login { password: crate::testutil::PASSWORD.into(), keyfile: None, ..Default::default() };
        let crate::server::remote::Opened::Online(other, _) = crate::server::remote::RemoteStore::open(srv.target(), &srv.fp, crate::testutil::USER, crate::server::client::Secret::Login(login), crate::server::client::OtpInput::default(), &data) else {
            panic!("zweiter PC nicht online");
        };
        crate::store::Store::file(&other).unwrap().set_favorite(&c.id, true).unwrap();
        drop(other);
        poll_until(&mut app, |a| a.is_favorite(&c.id));
        assert_eq!(app.visible_favorites().len(), 1);
        srv.stop();
        poll_until(&mut app, is_offline);
        assert_eq!(app.favorite_refusal().as_deref(), Some(read_only_text()));
        app.new_dialogs.clear();
        app.set_favorite(&c.id, false);
        assert!(app.is_favorite(&c.id) && app.new_dialogs.len() == 1, "Meldung, nichts geändert");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Unbekanntes Zertifikat bei der Anmeldung: Fingerabdruck-Dialog statt Anmeldung. Erst nach
    /// dem Bestätigen geht es weiter, gespeichert wird der Fingerabdruck erst mit der gelungenen
    /// Anmeldung.
    #[test]
    fn server_fingerprint_saved_after_login() {
        let (mut app, srv, _g) = server_app(true);
        app.open_server_entry(0);
        app.login.as_mut().unwrap().password = crate::testutil::PASSWORD.into();
        app.login_submit_blocking();
        assert!(!app.db_ready() && app.new_dialogs.len() == 1, "Fingerabdruck-Dialog");
        assert!(app.db_reg.known_hosts.is_empty());
        app.new_dialogs.clear();
        let host = srv.target().host_id();
        app.confirmed_hosts.insert(host.clone(), srv.fp.clone());
        app.login.as_mut().unwrap().password = "falsch".into();
        app.login_submit_blocking();
        assert!(!app.db_ready() && app.db_reg.known_hosts.is_empty(), "nicht vor der Anmeldung gespeichert");
        app.login.as_mut().unwrap().password = crate::testutil::PASSWORD.into();
        app.login_submit_blocking();
        assert!(app.db_ready(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert_eq!(app.db_reg.known_hosts.get(&host), Some(&srv.fp));
        assert_eq!(crate::dbreg::Registry::load(&test_dir()).known_hosts.get(&host), Some(&srv.fp));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Ein bestätigter Fingerabdruck wird nur mit einer Anmeldung am Server gespeichert. Öffnet
    /// nur die Cache-Kopie (unter der Adresse meldet sich ein anderes Zertifikat, etwa ohne VPN
    /// der Hoster), hat er nichts bewiesen und darf nicht hängen bleiben.
    #[test]
    fn confirmed_fingerprint_needs_online_login() {
        let (mut app, srv, _g) = server_app(true);
        let host = srv.target().host_id();
        app.confirmed_hosts.insert(host.clone(), srv.fp.clone());
        app.open_server_entry(0);
        app.login.as_mut().unwrap().password = crate::testutil::PASSWORD.into();
        app.login_submit_blocking();
        assert!(app.db_ready() && !is_offline(&app), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        app.close_db();
        let wrong = format!("SHA256:{}", ["AB"; 32].join(":"));
        app.db_reg.known_hosts.clear();
        app.confirmed_hosts.insert(host.clone(), wrong);
        app.open_server_entry(0);
        if let Some(l) = app.login.as_mut() {
            l.password = crate::testutil::PASSWORD.into();
        }
        app.login_submit_blocking();
        assert!(app.db_ready() && is_offline(&app), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert_eq!(app.db_reg.known_hosts.get(&host), None, "nicht gespeichert");
        assert_eq!(app.confirmed_hosts.get(&host), None, "auch nicht für diese Sitzung");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    // ---- Auf den Server umziehen -------------------------------------------------

    /// Datei-Datenbank `test.rdpdb` (angemeldet, mit der Verbindung "DC01"), daneben unter
    /// `server\` ein Server im selben Prozess. Liefert dazu seine Adresse ohne `/db/`.
    fn move_app(tls: bool) -> (App, crate::testutil::TestServer, String, std::sync::MutexGuard<'static, ()>) {
        let (mut app, g) = test_app_with_data_dir();
        std::fs::create_dir_all(test_dir().join("server")).unwrap();
        let srv = crate::testutil::TestServer::start(&test_dir().join("server"), tls);
        app.save_conn(named("DC01"));
        assert!(has_conn(&app, "DC01") && app.db.remote().is_none());
        let addr = srv.target().base;
        (app, srv, addr, g)
    }

    /// Dateien im Cache-Ordner (Cache-Kopien, Stände, Reste von Temp-Dateien).
    fn cache_files() -> Vec<std::path::PathBuf> {
        std::fs::read_dir(test_dir().join("cache")).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    }

    /// Ein Server bis 1.3.3 kennt pausierte Konten nicht: mit einem in der Datei kein Umzug dorthin.
    #[test]
    fn move_with_paused_account_needs_new_server() {
        use std::io::{Read, Write};
        let (mut app, _srv, _addr, _g) = move_app(true);
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}", l.local_addr().unwrap());
        let old_server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.read(&mut [0u8; 2048]);
            let body = r#"{"ok":true,"server":"rdpm-server","version":"1.3.3"}"#;
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        let ops = app.db.file().unwrap();
        ops.add_user("test", "Test", crate::dbfile::file::Role::Reader, Default::default(), "start-kennwort-1").unwrap();
        let u = ops.users().into_iter().find(|u| u.username == "test").unwrap();
        ops.update_user(&u.id, &u.display_name, u.role, crate::dbfile::file::AccountState::Paused, u.required).unwrap();
        assert_eq!(app.move_to_server(&addr, "umzug", "code", "").unwrap_err(), crate::server::remote::no_pause_text());
        old_server.join().unwrap();
        assert!(app.db.remote().is_none());
    }

    /// Umzug: danach ist der Eintrag eine Server-Datenbank mit denselben Daten, ohne neues
    /// Anmelden; die bisherige Datei liegt unverändert da, der Server hat `<name>.rdpdb`, der
    /// Fingerabdruck ist gespeichert, Cache-Kopie und Rückspiel-Stand liegen im Datenordner.
    #[test]
    fn move_to_server_switches_entry() {
        let (mut app, srv, addr, _g) = move_app(true);
        let id = app.db.file().unwrap().db_id();
        let old = app.db.file().unwrap().path().to_path_buf();
        let kek = app.kek.clone().expect("angemeldet").0;
        app.db.checkpoint();
        let before = std::fs::read(&old).unwrap();
        app.new_dialogs.clear();
        app.move_to_server(&addr, "umzug", crate::testutil::INIT, &srv.fp).unwrap();
        assert!(app.db_ready() && app.login.is_none() && app.login_pending.is_none(), "kein Anmeldebildschirm");
        assert!(app.db.remote().is_some() && !is_offline(&app));
        assert_eq!(app.db_reg.list.len(), 1);
        let e = &app.db_reg.list[app.db_reg.active];
        let url = format!("{addr}/db/umzug");
        assert!(e.is_server() && e.url == url, "{e:?}");
        assert_eq!(app.db.file().unwrap().db_id(), id);
        assert!(has_conn(&app, "DC01"), "gleiche Daten");
        assert_eq!(app.kek.as_ref().map(|k| k.0), Some(kek), "Kontoschlüssel bleibt");
        assert_eq!(app.new_dialogs.len(), 1, "Meldung mit dem Pfad der bisherigen Datei");
        assert_eq!(std::fs::read(&old).unwrap(), before, "bisherige Datei unverändert");
        assert!(srv.dir.join("srv").join("umzug.rdpdb").is_file());
        assert!(crate::server::remote::cache_path(&test_dir(), &url).is_file() && crate::server::remote::stand_path(&test_dir(), &url).is_file());
        assert_eq!(cache_files().len(), 2, "keine Temp-Datei übrig: {:?}", cache_files());
        let host = srv.target().host_id();
        assert_eq!(app.db_reg.known_hosts.get(&host), Some(&srv.fp));
        let reg = crate::dbreg::Registry::load(&test_dir());
        assert!(reg.list[0].is_server() && reg.list[0].url == url);
        assert_eq!(reg.known_hosts.get(&host), Some(&srv.fp));
        // Geschrieben wird jetzt über den Server
        app.new_dialogs.clear();
        app.save_conn(named("Neu"));
        assert!(app.new_dialogs.is_empty() && has_conn(&app, "Neu"));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Name am Server schon vergeben (eine andere Datenbank, direkt hochgeladen, also nicht in der
    /// Liste): der Server lehnt mit 409 ab, sein Text kommt an, der Eintrag bleibt eine Datei,
    /// keine Temp-Datei bleibt liegen und die Datei am Server ist unverändert.
    #[test]
    fn move_to_server_name_taken_keeps_file_entry() {
        let (mut app, srv, addr, _g) = move_app(false);
        let other = test_dir().join("fremd.rdpdb");
        let login = crate::dbfile::file::Login { password: "anders".into(), keyfile: None, ..Default::default() };
        drop(crate::dbfile::file::DbFile::create(&other, "Fremd", "jemand", "Jemand", &login, crate::dbfile::crypto::KdfParams::minimum()).unwrap());
        let taken = crate::server::client::ServerTarget::parse(&format!("{addr}/db/belegt")).unwrap();
        crate::server::client::HttpRemote::upload_new(&taken, "", crate::testutil::INIT, &other, false).unwrap();
        let on_server = srv.dir.join("srv").join("belegt.rdpdb");
        let before = std::fs::read(&on_server).expect("Name am Server belegt");
        assert!(!app.db_reg.list.iter().any(|e| e.is_server()), "die Listenprüfung greift nicht");
        app.new_dialogs.clear();
        let err = app.move_to_server(&addr, "belegt", crate::testutil::INIT, "").unwrap_err();
        assert_eq!(err, "Diese Datenbank gibt es auf dem Server schon.", "Text des Servers (409)");
        assert!(!app.db_reg.list[0].is_server() && app.db_reg.active == 0);
        assert!(app.db_ready() && app.db.remote().is_none() && app.new_dialogs.is_empty());
        assert_eq!(app.db.file().unwrap().path(), test_dir().join(crate::testutil::FILE));
        assert!(cache_files().is_empty(), "keine Temp-Datei, keine Cache-Kopie: {:?}", cache_files());
        assert_eq!(std::fs::read(&on_server).unwrap(), before, "Datei am Server unverändert");
        assert!(!crate::dbreg::Registry::load(&test_dir()).list[0].is_server());
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Falscher Einrichtungscode: Meldung, nichts geändert, nichts am Server.
    #[test]
    fn move_to_server_wrong_init_token() {
        let (mut app, srv, addr, _g) = move_app(true);
        let err = app.move_to_server(&addr, "umzug", "falsch", &srv.fp).unwrap_err();
        assert!(err.contains("Einrichtungscode"), "{err}");
        assert!(!app.db_reg.list[0].is_server() && app.db.remote().is_none() && app.db_ready());
        assert!(!srv.dir.join("srv").join("umzug.rdpdb").exists());
        assert!(cache_files().is_empty(), "{:?}", cache_files());
        assert!(app.db_reg.known_hosts.is_empty(), "Fingerabdruck erst nach gelungenem Umzug");
        assert!(!crate::dbreg::Registry::load(&test_dir()).list[0].is_server());
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Umziehen geht nur bei einer Datei-Datenbank, nur als Admin und nur entsperrt; sonst ist der
    /// Menüeintrag ausgegraut (`can_move_to_server`) und der Umzug lehnt ab.
    #[test]
    fn move_to_server_only_for_admin_file_db() {
        let (mut app, srv, addr, _g) = move_app(false);
        assert!(app.can_move_to_server());
        // Gesperrt
        app.lock();
        assert!(!app.can_move_to_server());
        assert!(app.unlock(&pw(crate::testutil::PASSWORD)));
        // Konto ohne Adminrechte (Rolle mit signiertem Protokolleintrag)
        let (file, kek) = (app.db.file().unwrap().path().to_path_buf(), app.kek.clone().unwrap());
        let set_role = |role| crate::dbfile::file::DbFile::open_with_kek(&file, crate::testutil::USER, &kek).unwrap().force_own_role(role);
        app.release_db();
        set_role(crate::dbfile::file::Role::Editor);
        app.reopen_db(&file, crate::testutil::USER, kek.clone()).unwrap();
        assert_eq!(app.db.file().unwrap().me().role, crate::dbfile::file::Role::Editor);
        assert!(!app.can_move_to_server());
        assert!(app.move_to_server(&addr, "umzug", crate::testutil::INIT, "").is_err());
        assert!(!srv.dir.join("srv").join("umzug.rdpdb").exists());
        app.release_db();
        set_role(crate::dbfile::file::Role::Admin);
        app.reopen_db(&file, crate::testutil::USER, kek.clone()).unwrap();
        // Server-Datenbank
        app.move_to_server(&addr, "umzug", crate::testutil::INIT, "").unwrap();
        assert!(!app.can_move_to_server(), "bei einer Server-Datenbank ausgegraut");
        let err = app.move_to_server(&addr, "noch-einer", crate::testutil::INIT, "").unwrap_err();
        assert!(!err.is_empty() && !srv.dir.join("srv").join("noch-einer.rdpdb").exists());
        // Ohne Datenbank
        app.close_db();
        assert!(!app.can_move_to_server());
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    // ---- Konten: Anmeldung mit OTP, Pflichtwechsel, eigenes Kennwort ---------------------

    const START: &str = "start-kennwort-1";
    const NEU: &str = "neues-kennwort-1";

    /// Der einzige neue Dialog als `ChangePwDlg` (aus `new_dialogs` genommen).
    fn take_changepw(app: &mut App) -> Box<dyn DialogView> {
        assert_eq!(app.new_dialogs.len(), 1, "genau ein Dialog");
        let mut d = app.new_dialogs.pop().unwrap();
        assert!(d.as_any().is_some_and(|a| a.is::<crate::dialogs::accounts::ChangePwDlg>()), "Kennwort ändern");
        d
    }

    fn changepw(d: &mut Box<dyn DialogView>) -> &mut crate::dialogs::accounts::ChangePwDlg {
        d.as_any().and_then(|a| a.downcast_mut::<crate::dialogs::accounts::ChangePwDlg>()).unwrap()
    }

    /// Ein vom Administrator angelegtes Konto meldet sich mit dem Startkennwort an: die Datenbank
    /// ist offen, davor der erzwungene Dialog "Kennwort ändern". "Abmelden" schließt sie.
    #[test]
    fn first_login_forces_password_change() {
        let (app, _g) = test_app_with_data_dir();
        let ops = app.db.file().unwrap();
        ops.add_user("leser", "Leser", crate::dbfile::file::Role::Reader, crate::dbfile::file::Required::default(), START).unwrap();
        drop(app);
        let mut app = test_app();
        let l = app.login.as_mut().expect("Anmeldebildschirm");
        l.user = "leser".into();
        l.password = START.into();
        app.login_submit_blocking();
        assert!(app.db_ready(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert!(app.db.file().unwrap().me().must_change);
        let mut d = take_changepw(&mut app);
        assert!(app.must_change() && !app.start_done, "Startaktionen warten auf den Wechsel");
        let c = changepw(&mut d);
        assert!(c.forced);
        // "Abmelden" statt "Abbrechen"
        assert!(!c.cancel(&mut app), "Dialog geht zu");
        assert!(app.no_db(), "Datenbank geschlossen");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Steht unter den offenen oder neuen Dialogen ein "Kennwort ändern"?
    fn has_changepw(app: &mut App) -> bool {
        app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).any(|d| d.as_any().is_some_and(|a| a.is::<crate::dialogs::accounts::ChangePwDlg>()))
    }

    /// Auf dem Anmeldebildschirm als `leser` mit `password` anmelden.
    fn login_as_leser(app: &mut App, password: &str) {
        let l = app.login.as_mut().expect("Anmeldebildschirm");
        l.user = "leser".into();
        l.password = password.into();
        app.login_submit_blocking();
        assert!(app.db_ready(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
    }

    fn rdp_conn(app: &mut App, d: RdpDisplay) -> Connection {
        let c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        let mut p = SettingProfile::new(Protocol::Rdp, false);
        p.data = ProtoSettings::Rdp(RdpSettings { display: d, ..Default::default() });
        let mut c = c;
        c.setting = Some(p.id.clone());
        assert!(app.save_profile(p));
        app.save_conn(c.clone());
        c
    }

    fn tab_default(res: &str) -> crate::rdp_personal::RdpDefault {
        use crate::rdp_personal::{RdpDefault, WindowVals};
        RdpDefault { window: Some(WindowVals { display: RdpDisplay::Tab, resolution: res.into(), ..Default::default() }), ..Default::default() }
    }

    fn rdp_of(s: &ProtoSettings) -> &RdpSettings {
        match s {
            ProtoSettings::Rdp(r) => r,
            _ => panic!("kein RDP"),
        }
    }

    #[test]
    fn build_spec_applies_personal_default() {
        let (mut app, _g) = test_app_with_data_dir();
        let c = rdp_conn(&mut app, RdpDisplay::Fullscreen);
        app.set_rdp_default(tab_default("1920x1200")).unwrap();
        let r = rdp_of(&app.build_spec(&c, None).settings).clone();
        assert_eq!((r.display, r.resolution.as_str()), (RdpDisplay::Tab, "1920x1200"));
        assert_eq!(rdp_of(&app.effective_settings(&c)).display, RdpDisplay::Fullscreen);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Hohe DPI: der alte gemeinsame Wert, darüber die Verbindung, darüber die persönliche Anzeige;
    /// mit gewählter Gruppeneinstellung ohne die persönliche.
    #[test]
    fn high_dpi_connection_and_personal() {
        let (mut app, _g) = test_app_with_data_dir();
        let c = rdp_conn(&mut app, RdpDisplay::Tab);
        let on = |app: &App, c: &Connection| app.build_spec(c, None).rdp_cfg.high_dpi;
        assert!(!on(&app, &c), "Vorgabe aus");
        let cfg = crate::model::RdpConfig { high_dpi: true, ..Default::default() };
        app.db.set_config(Protocol::Rdp, &cfg).unwrap();
        assert!(on(&app, &c), "nie gesetzt: wie bisher für alle");
        let mut p = app.profile(c.setting.as_deref().unwrap()).unwrap().clone();
        p.data = ProtoSettings::Rdp(RdpSettings { high_dpi: Some(false), ..Default::default() });
        assert!(app.save_profile(p));
        assert!(!on(&app, &c), "Verbindung: aus");
        app.set_rdp_default(tab_default("1920x1200")).unwrap();
        assert!(!on(&app, &c), "persönlicher Standard ohne Angabe ändert nichts");
        let mut d = tab_default("1920x1200");
        d.window.as_mut().unwrap().high_dpi = Some(true);
        app.set_rdp_default(d).unwrap();
        assert!(on(&app, &c), "persönlich: an");
        assert!(!app.build_spec_as_chosen(&c, None).rdp_cfg.high_dpi, "ohne persönliche Schicht");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Neu verbinden und Abmelden: ohne eigenen Wert wie bisher für alle eingestellt, sonst der der
    /// Verbindung.
    #[test]
    fn old_shared_rdp_values_stay_until_set() {
        let (mut app, _g) = test_app_with_data_dir();
        let c = rdp_conn(&mut app, RdpDisplay::Tab);
        let cfg = RdpConfig { auto_reconnect: false, logoff_on_disconnect: true, logoff_via_keyboard: true, ..Default::default() };
        app.db.set_config(Protocol::Rdp, &cfg).unwrap();
        let of = |app: &App| {
            let r = app.build_spec(&c, None).rdp_cfg;
            (r.auto_reconnect, r.logoff_on_disconnect, r.logoff_via_keyboard)
        };
        assert_eq!(of(&app), (false, true, true));
        let mut p = app.profile(c.setting.as_deref().unwrap()).unwrap().clone();
        p.data = ProtoSettings::Rdp(RdpSettings { auto_reconnect: Some(true), logoff_on_disconnect: Some(false), ..Default::default() });
        assert!(app.save_profile(p));
        assert_eq!(of(&app), (true, false, true));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn connect_with_group_setting_ignores_personal() {
        let (mut app, _g) = test_app_with_data_dir();
        let c = rdp_conn(&mut app, RdpDisplay::Fullscreen);
        let mut g = SettingProfile::new(Protocol::Rdp, true);
        g.data = ProtoSettings::Rdp(RdpSettings { display: RdpDisplay::Window, resolution: "800x600".into(), ..Default::default() });
        assert!(app.save_profile(g.clone()));
        app.set_rdp_default(tab_default("1920x1200")).unwrap();
        let mut tmp = c.clone();
        tmp.setting = Some(g.id.clone());
        let r = rdp_of(&app.build_spec_as_chosen(&tmp, None).settings).clone();
        assert_eq!((r.display, r.resolution.as_str()), (RdpDisplay::Window, "800x600"));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn quick_connect_gets_default_only() {
        let (mut app, _g) = test_app_with_data_dir();
        app.set_rdp_default(tab_default("1920x1200")).unwrap();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.id = "QC-abc".into();
        let r = rdp_of(&app.build_spec(&c, None).settings).clone();
        assert_eq!((r.display, r.resolution.as_str()), (RdpDisplay::Tab, "1920x1200"));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// VNC-Verbindungen ganz ohne Einstellung: mit eingerichtetem TightVNC wie bisher, sonst
    /// eingebaut. Eigene oder geerbte Einstellungen gelten, wie sie gespeichert sind.
    #[test]
    fn vnc_without_settings_uses_builtin_unless_tightvnc_is_set_up() {
        let (mut app, _g) = test_app_with_data_dir();
        let vnc = |app: &App, c: &Connection| match app.effective_settings(c) {
            ProtoSettings::Vnc(v) => v,
            other => panic!("{other:?}"),
        };
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Vnc);
        assert!(vnc(&app, &c).builtin, "nichts eingerichtet");
        app.db.set_config(Protocol::Vnc, &VncConfig { ultravnc_path: "C:\\uvnc.exe".into(), ..Default::default() }).unwrap();
        assert!(vnc(&app, &c).builtin, "UltraVNC galt ohne Einstellung noch nie");
        app.db.set_config(Protocol::Vnc, &VncConfig { tightvnc_path: "C:\\tvnviewer.exe".into(), ..Default::default() }).unwrap();
        let v = vnc(&app, &c);
        assert_eq!((v.builtin, v.app), (false, VncApp::TightVnc));

        let mut p = SettingProfile::new(Protocol::Vnc, false);
        c.setting = Some(p.id.clone());
        app.save_profile(p.clone());
        assert!(vnc(&app, &c).builtin, "eigene Einstellung, neu angelegt");
        p.data = ProtoSettings::Vnc(VncSettings { builtin: false, app: VncApp::UltraVnc, ..Default::default() });
        app.save_profile(p);
        assert_eq!((vnc(&app, &c).builtin, vnc(&app, &c).app), (false, VncApp::UltraVnc));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn non_rdp_untouched() {
        let (mut app, _g) = test_app_with_data_dir();
        let v = Connection::new(ROOT_FOLDER, Protocol::Vnc);
        let w = Connection::new(ROOT_FOLDER, Protocol::Web);
        let before = (app.build_spec(&v, None).settings, app.build_spec(&w, None).settings);
        app.set_rdp_default(tab_default("1920x1200")).unwrap();
        let after = (app.build_spec(&v, None).settings, app.build_spec(&w, None).settings);
        assert!(before == after);
        assert!(app.personal_rdp_note(&v).is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn exception_kept_for_trashed_connection() {
        use crate::rdp_personal::{ExBlock, RdpException};
        let (mut app, _g) = test_app_with_data_dir();
        let mut c = rdp_conn(&mut app, RdpDisplay::Fullscreen);
        app.set_rdp_exception(&c.id, Some(RdpException { window: Some(ExBlock::Connection), ..Default::default() })).unwrap();
        c.deleted = true;
        app.save_conn(c.clone());
        app.set_rdp_default(tab_default("1280x1024")).unwrap();
        assert!(app.prefs.rdp_exceptions.contains_key(&c.id));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn personal_refused_before_password_change() {
        let (mut app, _g) = test_app_with_data_dir();
        let c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        app.save_conn(c.clone());
        app.db.file().unwrap().add_user("leser", "Leser", crate::dbfile::file::Role::Reader, crate::dbfile::file::Required::default(), START).unwrap();
        drop(app);
        let mut app = test_app();
        login_as_leser(&mut app, START);
        let _d = take_changepw(&mut app);
        assert_eq!(app.set_rdp_default(tab_default("1920x1200")), Err(crate::dbfile::prefs::need_password_change().into()));
        assert_eq!(app.set_rdp_exception(&c.id, Some(Default::default())), Err(crate::dbfile::prefs::need_password_change().into()));
        drop(_d);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn personal_note_names_source() {
        use crate::rdp_personal::{ExBlock, LookVals, RdpException};
        let (mut app, _g) = test_app_with_data_dir();
        let c = rdp_conn(&mut app, RdpDisplay::Fullscreen);
        assert!(app.personal_rdp_note(&c).is_none());
        app.set_rdp_default(tab_default("1920x1200")).unwrap();
        let n = app.personal_rdp_note(&c).unwrap();
        assert!(n.contains("dein Standard") && !n.contains("Ausnahme"), "{n}");
        app.set_rdp_exception(&c.id, Some(RdpException { look: Some(ExBlock::Own(LookVals::default())), ..Default::default() })).unwrap();
        let n = app.personal_rdp_note(&c).unwrap();
        assert!(n.contains("Darstellung: deine Ausnahme") && n.contains("Fenster und Auflösung: dein Standard"), "{n}");
        app.set_rdp_exception(&c.id, Some(RdpException { window: Some(ExBlock::Connection), ..Default::default() })).unwrap();
        assert!(app.personal_rdp_note(&c).is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Optionsteil und Standard einer neueren Fassung, die diese nicht lesen kann: Öffnen (Umstieg
    /// der Ansicht) und Favoriten lassen beide unverändert, Standard und Option werden abgelehnt.
    #[test]
    fn newer_fields_survive_open_and_refuse_writes() {
        let (mut app, _g) = test_app_with_data_dir();
        let c = rdp_conn(&mut app, RdpDisplay::Fullscreen);
        app.db.file().unwrap().update_prefs(&mut |p| {
            p.favorites = vec![c.id.clone()];
            (p.options, p.view) = (None, None);
            p.extra.insert("options".into(), serde_json::json!({"PingIpv4": 1}));
            p.extra.insert("rdp_default".into(), serde_json::json!({"sound": {"sound": "Zukunft", "audio_capture": false, "keyboard_hook": "Local"}}));
            true
        })
        .unwrap();
        let raw = |app: &App| {
            let p = app.db.file().unwrap().own_prefs();
            (p.unread.get("options").cloned(), p.unread.get("rdp_default").cloned())
        };
        let before = raw(&app);
        assert!(before.0.is_some() && before.1.is_some(), "{before:?}");
        drop(app);
        let mut app = test_app_logged_in();
        assert_eq!(raw(&app), before, "Öffnen lässt beide stehen");
        assert!(app.db.file().unwrap().own_prefs().view.is_some(), "Ansicht übernommen");
        assert!(app.is_favorite(&c.id));
        app.db.file().unwrap().set_favorite("c9", true).unwrap();
        assert_eq!(raw(&app), before, "Favorit lässt beide stehen");
        let newer = Err(crate::dbfile::prefs::newer_version().into());
        assert_eq!(app.set_rdp_default(tab_default("1920x1200")), newer);
        // Eine Option kommt nicht ins Konto, sie gilt lokal mit Hinweis
        let flip = if app.cfg_bool("PingIpv4") { "False" } else { "True" };
        app.set_cfg("PingIpv4", flip);
        app.flush_account();
        assert!(app.account_hint.as_deref().is_some_and(|h| h.contains(newer.as_ref().unwrap_err().as_str())), "{:?}", app.account_hint);
        assert_eq!(raw(&app), before);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    // ---- Wandernde Optionen -------------------------------------------------------

    /// Optionsteil der eigenen Kontozeile, frisch gelesen
    fn account_options(app: &App) -> Option<std::collections::BTreeMap<String, String>> {
        app.db.file().unwrap().own_prefs().options
    }

    /// Optionsteil der eigenen Kontozeile direkt ändern (wie ein anderer PC desselben Kontos)
    fn set_account_options(app: &App, f: impl Fn(&mut Option<std::collections::BTreeMap<String, String>>)) {
        app.db.file().unwrap().update_prefs(&mut |p| {
            f(&mut p.options);
            true
        }).unwrap();
    }

    /// Einstellung nur lokal setzen, ohne Puffer (wie ein älterer Client)
    fn set_local(app: &mut App, key: &str, value: &str) {
        app.db.set_setting(key, value);
        app.cfg.insert(key.into(), value.into());
    }

    fn opt(app: &App, key: &str) -> Option<String> {
        account_options(app).and_then(|o| o.get(key).cloned())
    }

    #[test]
    fn options_overlay_from_account() {
        let (mut app, _g) = test_app_with_data_dir();
        set_account_options(&app, |o| {
            o.get_or_insert_with(Default::default).insert("WarningOnClose".into(), "True".into());
        });
        set_local(&mut app, "WarningOnClose", "False");
        app.reload_all();
        assert!(app.cfg_bool("WarningOnClose"));
        assert_eq!(app.db.get_setting("WarningOnClose").as_deref(), Some("True"), "lokal gespiegelt");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Ein anderer PC hat eine Option im Konto geändert: das eigene Schreiben liest sie unter der
    /// Sperre mit, sie gilt sofort und nicht erst beim nächsten Neuladen.
    #[test]
    fn flush_applies_values_from_other_pc() {
        let (mut app, _g) = test_app_with_data_dir();
        set_account_options(&app, |o| {
            o.get_or_insert_with(Default::default).insert("WarningOnClose".into(), "True".into());
        });
        set_local(&mut app, "WarningOnClose", "False");
        let flip = if app.cfg_bool("PingIpv4") { "False" } else { "True" };
        app.set_cfg("PingIpv4", flip);
        app.flush_account();
        assert_eq!(opt(&app, "PingIpv4").as_deref(), Some(flip));
        assert!(app.cfg_bool("WarningOnClose"), "Wert des anderen PCs gilt");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn options_stay_local_for_pc_keys() {
        let (mut app, _g) = test_app_with_data_dir();
        set_local(&mut app, "ScreenshotPath", "C:\\lokal");
        set_local(&mut app, "ShowRequirementsCheck", "True");
        set_account_options(&app, |o| {
            let o = o.get_or_insert_with(Default::default);
            o.insert("ScreenshotPath".into(), "C:\\konto".into());
            o.insert("ShowRequirementsCheck".into(), "False".into());
        });
        app.reload_all();
        assert_eq!(app.cfg_str("ScreenshotPath"), "C:\\lokal");
        assert!(app.cfg_bool("ShowRequirementsCheck"));
        assert_eq!(app.db.get_setting("ScreenshotPath").as_deref(), Some("C:\\lokal"));
        assert_eq!(app.db.get_setting("ShowRequirementsCheck").as_deref(), Some("True"));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Fehlt der Optionsteil im Konto, übernimmt das Öffnen einmalig die Werte dieses PCs. Danach
    /// gewinnt das Konto, auch gegen eine spätere lokale Änderung ohne Puffer.
    #[test]
    fn migration_copies_local_once() {
        let (mut app, _g) = test_app_with_data_dir();
        set_account_options(&app, |o| *o = None);
        set_local(&mut app, "PingIpv4", "True");
        drop(app);
        let mut app = test_app_logged_in();
        let o = account_options(&app).expect("Umstieg");
        assert_eq!(o.get("PingIpv4").map(String::as_str), Some("True"));
        assert_eq!(o.len(), crate::dbreg::ACCOUNT_OPTION_KEYS.len(), "alle wandernden Schlüssel");
        set_local(&mut app, "PingIpv4", "False");
        drop(app);
        let app = test_app_logged_in();
        assert!(app.cfg_bool("PingIpv4"), "Kontowert gewinnt");
        assert_eq!(opt(&app, "PingIpv4").as_deref(), Some("True"), "kein zweiter Umstieg");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Kontozeile mit falscher Unterschrift (etwa nach einem Reset) gilt als leer: der Umstieg
    /// überschreibt sie mit den Werten dieses PCs, wie die nächste Änderung der Favoriten.
    #[test]
    fn migration_overwrites_unreadable_row() {
        let (mut app, _g) = test_app_with_data_dir();
        set_account_options(&app, |o| {
            o.get_or_insert_with(Default::default).insert("PingIpv4".into(), "False".into());
        });
        app.db.file().unwrap().set_favorite("c1", true).unwrap();
        set_local(&mut app, "PingIpv4", "True");
        let me = app.db.file().unwrap().me().id;
        drop(app);
        let conn = rusqlite::Connection::open(test_dir().join(crate::testutil::FILE)).unwrap();
        let mut sig: Vec<u8> = conn.query_row("SELECT sig FROM user_prefs WHERE user_id = ?1", [&me], |r| r.get(0)).unwrap();
        sig[0] ^= 1;
        conn.execute("UPDATE user_prefs SET sig = ?1 WHERE user_id = ?2", rusqlite::params![sig, me]).unwrap();
        drop(conn);
        let app = test_app_logged_in();
        let p = app.db.file().unwrap().own_prefs();
        assert_eq!(p.options.as_ref().and_then(|o| o.get("PingIpv4")).map(String::as_str), Some("True"), "Werte dieses PCs");
        assert!(p.favorites.is_empty(), "Zeile neu");
        assert!(app.cfg_bool("PingIpv4"));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Server weg (nur lesend): kein Umstieg, der Optionsteil fehlt weiter, die Werte gelten
    /// lokal. Beim nächsten Öffnen mit erreichbarem Server übernimmt der Umstieg.
    #[test]
    fn migration_retried_after_write_error() {
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, true);
        set_account_options(&app, |o| *o = None);
        set_local(&mut app, "PingIpv4", "True");
        drop(app);
        srv.stop();
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(app.db_ready() && is_offline(&app));
        assert_eq!(account_options(&app), None, "kein Umstieg");
        assert!(app.cfg_bool("PingIpv4"));
        drop(app);
        srv.restart();
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(app.db_ready() && !is_offline(&app));
        assert_eq!(opt(&app, "PingIpv4").as_deref(), Some("True"), "Umstieg beim nächsten Öffnen");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Schreiben scheitert (Server weg): der Wert gilt lokal, der Schlüssel ist vorgemerkt, die
    /// Statuszeile sagt es. Erneut offline geöffnet bleibt der lokale Wert. Mit erreichbarem Server
    /// steht er nach dem Öffnen im Konto, der alte Kontowert gewinnt nicht.
    #[test]
    fn failed_flush_is_pending_and_retried() {
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, true);
        set_account_options(&app, |o| {
            o.get_or_insert_with(Default::default).insert("PingIpv4".into(), "False".into());
        });
        app.reload_all();
        srv.stop();
        poll_until(&mut app, is_offline);
        app.set_cfg("PingIpv4", "True");
        app.flush_account();
        assert!(app.cfg_bool("PingIpv4"));
        assert_eq!(app.db.get_setting("PingIpv4").as_deref(), Some("True"));
        assert_eq!(app.db.get_setting(ACCOUNT_PENDING).as_deref(), Some("PingIpv4"));
        assert!(app.status.contains("Änderung gilt vorerst nur an diesem PC"), "{}", app.status);
        assert!(app.account_pending.is_empty() && app.account_due.is_none());
        drop(app);
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(is_offline(&app));
        assert!(app.cfg_bool("PingIpv4"), "vorgemerkt: Kontowert gewinnt nicht");
        drop(app);
        srv.restart();
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(!is_offline(&app));
        assert_eq!(opt(&app, "PingIpv4").as_deref(), Some("True"));
        assert!(app.cfg_bool("PingIpv4"));
        assert_eq!(app.db.get_setting(ACCOUNT_PENDING).as_deref().unwrap_or(""), "");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Ein gepufferter Schlüssel übersteht ein Neuladen mit anderem Kontowert und geht erst nach
    /// der Ruhezeit in einem Zug ins Konto.
    #[test]
    fn remote_reload_keeps_buffered_change() {
        let (mut app, _g) = test_app_with_data_dir();
        set_local(&mut app, "WarningOnClose", "True");
        app.set_cfg("WarningOnClose", "False");
        set_account_options(&app, |o| {
            o.get_or_insert_with(Default::default).insert("WarningOnClose".into(), "True".into());
        });
        app.reload_all();
        assert!(!app.cfg_bool("WarningOnClose"), "gepufferter Wert bleibt");
        assert_eq!(app.db.get_setting("WarningOnClose").as_deref(), Some("False"));
        let due = app.account_due.expect("Schreiben geplant");
        app.poll_account_flush_at(due - std::time::Duration::from_millis(1));
        assert_eq!(opt(&app, "WarningOnClose").as_deref(), Some("True"), "vor der Ruhezeit nichts geschrieben");
        app.poll_account_flush_at(due);
        assert_eq!(opt(&app, "WarningOnClose").as_deref(), Some("False"));
        assert!(app.account_pending.is_empty() && app.account_due.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    // ---- Wandernde Ansicht --------------------------------------------------------

    /// Ansichtsteil der eigenen Kontozeile, frisch gelesen
    fn account_view(app: &App) -> Option<std::collections::BTreeMap<String, String>> {
        app.db.file().unwrap().own_prefs().view
    }

    /// Ansichtsteil der eigenen Kontozeile direkt ändern (wie ein anderer PC desselben Kontos)
    fn set_account_view(app: &App, f: impl Fn(&mut Option<std::collections::BTreeMap<String, String>>)) {
        app.db.file().unwrap().update_prefs(&mut |p| {
            f(&mut p.view);
            true
        }).unwrap();
    }

    fn view_val(app: &App, key: &str) -> Option<String> {
        account_view(app).and_then(|v| v.get(key).cloned())
    }

    fn reg_val(app: &App, key: &str) -> Option<String> {
        app.db_reg.ui.get(key).cloned()
    }

    #[test]
    fn view_overlay_from_account_and_mirrored() {
        let (mut app, _g) = test_app_with_data_dir();
        assert!(app.cfg_bool("ShowToolbar"));
        set_account_view(&app, |v| *v = Some([("ShowToolbar".to_string(), "False".to_string())].into()));
        app.reload_all();
        assert!(!app.cfg_bool("ShowToolbar"));
        assert_eq!(reg_val(&app, "ShowToolbar").as_deref(), Some("False"));
        assert_eq!(crate::dbreg::Registry::load(&test_dir()).ui.get("ShowToolbar").map(String::as_str), Some("False"), "gespeichert");
        assert!(app.account_pending.is_empty(), "Spiegeln puffert nichts");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Vor der Anmeldung (Start mit Anmeldebildschirm, Sperrbildschirm) gilt `databases.json`, die
    /// Kontowerte erst danach. Ohne Anmeldung puffert `set_cfg` nichts fürs Konto.
    #[test]
    fn view_before_login_from_registry() {
        let (app, _g) = test_app_with_data_dir();
        set_account_view(&app, |v| {
            v.get_or_insert_with(Default::default).insert("ShowToolbar".into(), "False".into());
        });
        drop(app);
        let mut app = test_app();
        assert!(app.login.is_some() && !app.db_ready());
        assert!(app.cfg_bool("ShowToolbar"), "vor der Anmeldung databases.json");
        app.set_cfg_bool("ShowStatusStrip", false);
        assert!(app.account_pending.is_empty() && app.account_due.is_none(), "ohne Datenbank kein Puffer");
        assert_eq!(reg_val(&app, "ShowStatusStrip").as_deref(), Some("False"));
        crate::testutil::login(&mut app);
        assert!(!app.cfg_bool("ShowToolbar"), "Kontowert nach dem Entsperren");
        assert_eq!(reg_val(&app, "ShowToolbar").as_deref(), Some("False"));
        app.lock();
        app.set_cfg_bool("ShowToolbar", true);
        assert!(app.account_pending.is_empty() && app.account_due.is_none(), "gesperrt kein Puffer");
        assert_eq!(reg_val(&app, "ShowToolbar").as_deref(), Some("True"), "aber databases.json");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn design_language_font_never_roam() {
        for k in ["Design", "Language", "UiFont", "TreeFont", "UpdateCheck", "UpdateLast"] {
            assert!(!crate::dbreg::ACCOUNT_VIEW_KEYS.contains(&k), "{k}");
        }
        assert!(crate::dbreg::ACCOUNT_VIEW_KEYS.iter().all(|k| crate::dbreg::GLOBAL_KEYS.contains(k)));
        assert!(crate::mainui::TOOLBAR_KEYS.iter().all(|k| crate::dbreg::ACCOUNT_VIEW_KEYS.contains(k)));
        let (mut app, _g) = test_app_with_data_dir();
        let keys = ["Design", "Language", "TreeFont"];
        let before: Vec<(String, Option<String>)> = keys.iter().map(|k| (app.cfg_str(k), reg_val(&app, k))).collect();
        set_account_view(&app, |v| {
            let v = v.get_or_insert_with(Default::default);
            // Keine echte Sprache: die gilt für den ganzen Prozess
            for (k, val) in [("Design", "Dark"), ("Language", "xx-XX"), ("TreeFont", "Konto, 20")] {
                v.insert(k.into(), val.into());
            }
        });
        app.reload_all();
        let after: Vec<(String, Option<String>)> = keys.iter().map(|k| (app.cfg_str(k), reg_val(&app, k))).collect();
        assert_eq!(after, before);
        app.set_cfg("TreeFont", "Lokal, 11");
        assert!(app.account_pending.is_empty() && app.account_due.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Drei Klicks im Menü Ansicht: `databases.json` sofort, das Konto erst nach der Ruhezeit,
    /// in genau einem Schreibvorgang.
    #[test]
    fn view_menu_clicks_batched() {
        let (mut app, _g) = test_app_with_data_dir();
        // Jedes Schreiben versiegelt neu, die Zeile ändert sich also mit jedem Schreibvorgang
        let file = test_dir().join(crate::testutil::FILE);
        let digest = || -> Vec<Vec<u8>> {
            let c = rusqlite::Connection::open(&file).unwrap();
            let mut st = c.prepare("SELECT data FROM user_prefs ORDER BY user_id").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
        };
        let before = digest();
        app.set_cfg_bool("ShowStatusStrip", false);
        app.set_cfg_bool("ShowToolbar", false);
        app.set_cfg("FavoritesPosition", "Bottom");
        assert_eq!(digest(), before, "noch nichts im Konto");
        assert_eq!(crate::dbreg::Registry::load(&test_dir()).ui.get("FavoritesPosition").map(String::as_str), Some("Bottom"), "databases.json sofort");
        let due = app.account_due.expect("Schreiben geplant");
        app.poll_account_flush_at(due - std::time::Duration::from_millis(1));
        assert_eq!(digest(), before, "vor der Ruhezeit nichts geschrieben");
        app.poll_account_flush_at(due);
        let after = digest();
        assert_ne!(after, before);
        assert_eq!(view_val(&app, "ShowStatusStrip").as_deref(), Some("False"));
        assert_eq!(view_val(&app, "ShowToolbar").as_deref(), Some("False"));
        assert_eq!(view_val(&app, "FavoritesPosition").as_deref(), Some("Bottom"));
        app.poll_account_flush_at(due + std::time::Duration::from_secs(10));
        assert_eq!(digest(), after, "kein zweites Schreiben");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Zwei Datenbanken, je eigene Ansicht im Konto: der Wechsel schreibt erst den Puffer der
    /// alten und zeigt dann die Werte der neuen, zurück wieder die der alten.
    #[test]
    fn db_switch_flushes_and_switches_view() {
        let (mut app, _g) = test_app_with_data_dir();
        set_account_view(&app, |v| {
            v.get_or_insert_with(Default::default).insert("ShowStatusStrip".into(), "True".into());
        });
        app.reload_all();
        app.create_db(&NewDb { name: "B".into(), ..new_db_req("b.rdpdb") }).unwrap();
        let b = app.db_reg.active;
        set_account_view(&app, |v| {
            v.get_or_insert_with(Default::default).insert("ShowStatusStrip".into(), "False".into());
        });
        app.reload_all();
        assert!(!app.cfg_bool("ShowStatusStrip"));
        app.set_cfg("PersonalPosition", "Bottom");
        assert!(app.account_due.is_some());
        app.switch_db(0).unwrap();
        assert!(app.cfg_bool("ShowStatusStrip"), "Wert der neuen");
        assert_eq!(app.cfg_str("PersonalPosition"), "Top", "Konto der neuen");
        assert_eq!(reg_val(&app, "ShowStatusStrip").as_deref(), Some("True"));
        let pb = app.parked.get(&b).unwrap().0.file().unwrap().own_prefs();
        assert_eq!(pb.view.and_then(|v| v.get("PersonalPosition").cloned()).as_deref(), Some("Bottom"), "Puffer der alten geschrieben");
        app.switch_db(b).unwrap();
        assert!(!app.cfg_bool("ShowStatusStrip"));
        assert_eq!(app.cfg_str("PersonalPosition"), "Bottom");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    #[test]
    fn view_migration_from_registry() {
        let (mut app, _g) = test_app_with_data_dir();
        set_account_view(&app, |v| *v = None);
        app.db_reg.ui.insert("FavoritesPosition".into(), "Bottom".into());
        app.save_reg();
        drop(app);
        let app = test_app_logged_in();
        let v = account_view(&app).expect("Umstieg");
        assert_eq!(v.get("FavoritesPosition").map(String::as_str), Some("Bottom"));
        assert_eq!(v.get("ShowToolbar").map(String::as_str), Some("True"), "fehlende aus APP_DEFAULTS");
        assert!(v.keys().all(|k| crate::dbreg::ACCOUNT_VIEW_KEYS.contains(&k.as_str())));
        assert_eq!(app.cfg_str("FavoritesPosition"), "Bottom");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Vorgemerkte Ansicht gehört zu ihrer Datenbank: nachgeschrieben wird der Wert, der dort galt
    /// (lokale `.db3`), nicht der aus `databases.json`, den inzwischen eine andere gesetzt hat.
    #[test]
    fn view_pending_value_from_own_db() {
        let (mut app, _g) = test_app_with_data_dir();
        app.db.set_setting(ACCOUNT_PENDING, "ShowStatusStrip");
        app.db.set_setting("ShowStatusStrip", "False");
        app.db_reg.ui.insert("ShowStatusStrip".into(), "True".into());
        app.save_reg();
        drop(app);
        let app = test_app_logged_in();
        assert_eq!(view_val(&app, "ShowStatusStrip").as_deref(), Some("False"));
        assert!(!app.cfg_bool("ShowStatusStrip"));
        assert_eq!(reg_val(&app, "ShowStatusStrip").as_deref(), Some("False"));
        assert_eq!(app.db.get_setting(ACCOUNT_PENDING).as_deref().unwrap_or(""), "");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Scheitert das Schreiben beim Datenbankwechsel (Server weg), steht der Hinweis danach in
    /// der Statuszeile (nicht überschrieben von "Datenbank gewechselt") und im Logbuch der alten.
    /// Der Wert ist in deren lokaler `.db3` vorgemerkt.
    #[test]
    fn failed_flush_hint_survives_switch() {
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        srv.stop();
        poll_until(&mut app, is_offline);
        app.set_cfg_bool("ShowStatusStrip", false);
        app.create_db(&new_db_req("b.rdpdb")).unwrap();
        let hint = t("Änderung gilt vorerst nur an diesem PC", "Change applies only to this PC for now");
        assert!(app.status.contains(hint), "{}", app.status);
        let old = &app.parked.get(&0).unwrap().0;
        assert!(old.load_log("2000-01-01", "2100-01-01").iter().any(|e| e.message.contains(hint)), "im Logbuch");
        assert_eq!(old.get_setting(ACCOUNT_PENDING).as_deref(), Some("ShowStatusStrip"));
        assert_eq!(old.get_setting("ShowStatusStrip").as_deref(), Some("False"));
        app.new_dialogs.clear();
        app.close_db();
        assert!(!app.status.contains(hint), "nur einmal: {}", app.status);
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Umzug auf den Server: ein gepufferter Wert landet in der Kopie am Server, nicht in der
    /// bisherigen Datei.
    #[test]
    fn move_to_server_flushes_buffer() {
        let (mut app, srv, addr, _g) = move_app(true);
        app.set_cfg("PingIpv4", "True");
        app.set_cfg_bool("ShowToolbar", false);
        assert!(app.account_due.is_some());
        app.new_dialogs.clear();
        app.move_to_server(&addr, "umzug", crate::testutil::INIT, &srv.fp).unwrap();
        assert!(app.db.remote().is_some() && app.db_ready());
        assert_eq!(opt(&app, "PingIpv4").as_deref(), Some("True"));
        assert_eq!(view_val(&app, "ShowToolbar").as_deref(), Some("False"));
        assert!(app.cfg_bool("PingIpv4") && !app.cfg_bool("ShowToolbar"));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Favoriten: vor dem Pflichtwechsel ausgegraut mit Grund, danach darf auch ein Leser sie
    /// pflegen, an jeder Verbindung, die er sieht.
    #[test]
    fn favorite_refused_before_password_change() {
        let (mut app, _g) = test_app_with_data_dir();
        let c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        app.save_conn(c.clone());
        app.db.file().unwrap().add_user("leser", "Leser", crate::dbfile::file::Role::Reader, crate::dbfile::file::Required::default(), START).unwrap();
        drop(app);
        let mut app = test_app();
        login_as_leser(&mut app, START);
        let mut d = take_changepw(&mut app);
        assert_eq!(app.favorite_refusal(), Some(crate::dbfile::prefs::need_password_change()));
        let c2 = changepw(&mut d);
        c2.old = START.into();
        c2.new = NEU.into();
        c2.new2 = NEU.into();
        assert!(!c2.submit(&mut app));
        assert!(app.favorite_refusal().is_none());
        assert!(!app.can_edit_in(ROOT_FOLDER), "Leser");
        app.set_favorite(&c.id, true);
        assert!(app.new_dialogs.is_empty(), "keine Meldung");
        assert!(app.is_favorite(&c.id) && app.visible_favorites().len() == 1);
        drop(d);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Favorit auf eine Verbindung in einem geschützten Ordner, den das Konto nicht lesen darf:
    /// steht nicht im Abschnitt, bleibt aber in der Liste. IDs ohne Groß/Klein.
    #[test]
    fn favorite_without_access_hidden() {
        let (_g, mut app) = crate::testutil::demo_app("fav-noaccess", Some("leser"));
        let path = app.db.file().unwrap().path().to_path_buf();
        let hidden: String = rusqlite::Connection::open(&path)
            .unwrap()
            .query_row("SELECT c.id FROM connections c JOIN folders f ON f.id = c.folder_id WHERE f.restricted = 1 AND f.owner IS NULL", [], |r| r.get(0))
            .unwrap();
        assert!(app.conn(&hidden).is_none(), "leser sieht die Verbindung nicht");
        let mine = app.conns.iter().find(|c| !c.deleted && !app.in_personal(&c.parent)).expect("Demo: Team-Verbindung").id.clone();
        app.set_favorite(&hidden, true);
        app.set_favorite(&mine.to_uppercase(), true);
        assert!(app.new_dialogs.is_empty(), "keine Meldung");
        assert!(app.is_favorite(&hidden) && app.is_favorite(&mine));
        assert_eq!(app.visible_favorites().iter().map(|c| c.id.clone()).collect::<Vec<_>>(), [mine]);
    }

    /// Der erzwungene Wechsel gelingt: `must_change` ist weg, die ausgesetzten Startaktionen laufen,
    /// und weder Entsperren noch die nächste Anmeldung bringen den Dialog wieder.
    #[test]
    fn forced_change_succeeds_and_stays_done() {
        let (app, _g) = test_app_with_data_dir();
        app.db.file().unwrap().add_user("leser", "Leser", crate::dbfile::file::Role::Reader, crate::dbfile::file::Required::default(), START).unwrap();
        drop(app);
        let mut app = test_app();
        login_as_leser(&mut app, START);
        let mut d = take_changepw(&mut app);
        let c = changepw(&mut d);
        c.old = START.into();
        c.new = NEU.into();
        c.new2 = NEU.into();
        assert!(!c.submit(&mut app), "geändert: geht zu");
        assert!(!app.must_change() && !app.db.file().unwrap().me().must_change);
        assert!(app.start_done, "Startaktionen nachgeholt");
        assert!(!has_changepw(&mut app));
        app.lock();
        assert!(app.unlock(&pw(NEU)));
        assert!(!has_changepw(&mut app), "nicht nach dem Entsperren");
        drop(d);
        drop(app);
        let mut app = test_app();
        login_as_leser(&mut app, NEU);
        assert!(!has_changepw(&mut app), "nicht bei der nächsten Anmeldung");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Mit offenem Pflichtwechsel zu einer anderen Datenbank und zurück (geparkt, angemeldet): der
    /// erzwungene Dialog kommt wieder.
    #[test]
    fn switching_back_keeps_forced_change() {
        let (mut app, _g) = test_app_with_data_dir();
        app.db.file().unwrap().add_user("leser", "Leser", crate::dbfile::file::Role::Reader, crate::dbfile::file::Required::default(), START).unwrap();
        app.create_db(&new_db_req("b.rdpdb")).unwrap();
        let b = app.db_reg.active;
        // Die Testdatenbank nicht als Admin geparkt lassen: Anmeldung als Leser
        app.release_parked(0);
        app.switch_db(0).unwrap();
        login_as_leser(&mut app, START);
        assert!(has_changepw(&mut app));
        // Am Dialog vorbei umgeschaltet (etwa über die Sprungliste)
        app.new_dialogs.clear();
        app.switch_db(b).unwrap();
        assert!(app.db_ready() && !app.must_change() && !has_changepw(&mut app));
        app.switch_db(0).unwrap();
        assert!(app.must_change() && app.db_ready());
        let mut d = take_changepw(&mut app);
        assert!(changepw(&mut d).forced, "wieder erzwungen");
        drop(d);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Leser hebt seine Rolle direkt in der Datei auf Administrator: angemeldet wird er als Leser,
    /// sieht keine Kennwörter, und Logbuch und Statuszeile sagen, dass die Datei außerhalb des
    /// Programms geändert wurde. Der Administrator daneben öffnet unverändert.
    #[test]
    fn raised_role_in_file_logs_in_as_reader() {
        let (app, _g) = test_app_with_data_dir();
        app.db.file().unwrap().add_user("leser", "Leser", crate::dbfile::file::Role::Reader, crate::dbfile::file::Required::default(), START).unwrap();
        drop(app);
        rusqlite::Connection::open(test_dir().join(crate::testutil::FILE)).unwrap().execute("UPDATE users SET role='admin' WHERE username='leser'", []).unwrap();
        let mut app = test_app();
        login_as_leser(&mut app, START);
        assert!(!app.may_reveal_in(ROOT_FOLDER) && !app.can_edit() && !app.is_admin());
        assert_eq!(app.db.file().unwrap().me().role, crate::dbfile::file::Role::Reader);
        assert!(app.status.contains(role_downgraded_text()), "{}", app.status);
        drop(app);
        let mut app = test_app();
        app.login.as_mut().unwrap().user = crate::testutil::USER.into();
        crate::testutil::login(&mut app);
        assert!(app.is_admin() && app.may_reveal_in(ROOT_FOLDER) && !app.db.file().unwrap().role_downgraded());
        assert!(!app.status.contains(role_downgraded_text()));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Umzug einer Datei, deren Konto schon OTP hat: der Server kennt das Geheimnis noch nicht,
    /// also fragt der Anmeldebildschirm nur nach dem Code (keine Fehlermeldung). Mit dem Code ist
    /// die Datenbank offen und das Geheimnis für den Server verpackt.
    #[test]
    fn move_to_server_with_otp_asks_for_code() {
        let (mut app, srv, addr, _g) = move_app(false);
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "admin");
        app.db.file().unwrap().set_own_otp(&pw(crate::testutil::PASSWORD), Some(&secret), None).unwrap();
        app.new_dialogs.clear();
        app.move_to_server(&addr, "umzug", crate::testutil::INIT, "").unwrap();
        assert!(srv.dir.join("srv").join("umzug.rdpdb").is_file(), "umgezogen");
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(l.need_otp && l.kek.is_some() && l.password.is_empty());
        assert_eq!(l.error.as_deref(), Some("Bitte den OTP-Code eingeben."));
        assert!(app.db_reg.list[0].is_server() && !app.db_ready());
        assert_eq!(app.new_dialogs.len(), 1, "nur der Hinweis auf den Umzug, kein Fehler");
        app.new_dialogs.clear();
        app.login.as_mut().unwrap().otp = crate::otp::current_code(&secret).unwrap();
        app.login_submit_blocking();
        assert!(app.db_ready() && app.db.remote().is_some(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert!(has_conn(&app, "DC01"));
        assert!(app.entry_ticket(0).is_some(), "Ticket nach dem Neuverpacken");
        let blob: Option<Vec<u8>> = rusqlite::Connection::open(srv.dir.join("srv").join("umzug.rdpdb"))
            .unwrap()
            .query_row("SELECT otp_server FROM users WHERE username='admin'", [], |r| r.get(0))
            .unwrap();
        assert!(blob.is_some(), "otp_server am Server");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gemerkt angemeldet, dann das eigene Kennwort geändert: `remember.json` bekommt den neuen
    /// Schlüssel, der Neustart öffnet ohne Anmeldebildschirm.
    #[test]
    fn remembered_login_survives_password_change() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("merk.rdpdb") }).unwrap();
        let id = app.db.file().unwrap().db_id();
        let old = app.kek.clone().unwrap();
        let mut d = crate::dialogs::accounts::ChangePwDlg::new(false);
        d.old = "pw-test-1".into();
        d.new = "kurz".into();
        d.new2 = "kurz".into();
        assert!(d.submit(&mut app), "zu kurz: bleibt offen");
        assert!(d.error.is_some());
        d.new = NEU.into();
        d.new2 = "anderes-kennwort".into();
        assert!(d.submit(&mut app), "ungleich: bleibt offen");
        d.old = "falsch-falsch".into();
        d.new2 = NEU.into();
        assert!(d.submit(&mut app), "falsches altes Kennwort: bleibt offen");
        d.old = "pw-test-1".into();
        assert!(!d.submit(&mut app), "geändert: geht zu");
        assert!(app.status.contains("Kennwort geändert."), "{}", app.status);
        assert_ne!(app.kek.as_ref().unwrap().0, old.0, "neuer Kontoschlüssel");
        assert!(remembered(&id));
        drop(app);
        let app = test_app();
        assert!(app.db_ready() && app.login.is_none(), "ohne Anmeldung offen: {:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert_eq!(app.db.file().unwrap().db_id(), id);
        assert!(app.db.file().unwrap().check_password(&pw(NEU)));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Datei-Datenbank, Konto mit OTP: das erste Abschicken ohne Code fragt nach ihm, das Kennwort
    /// bleibt stehen; ein falscher Code leert nur das OTP-Feld; mit dem richtigen ist sie offen.
    #[test]
    fn login_asks_for_otp_then_opens() {
        let (app, _g) = test_app_with_data_dir();
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "admin");
        app.db.file().unwrap().set_own_otp(&pw(crate::testutil::PASSWORD), Some(&secret), None).unwrap();
        drop(app);
        let mut app = test_app();
        app.login.as_mut().expect("Anmeldebildschirm").password = crate::testutil::PASSWORD.into();
        app.login_submit_blocking();
        let l = app.login.as_ref().expect("noch angemeldet wird nicht");
        assert!(l.need_otp && l.focus_otp && !app.db_ready());
        assert_eq!(l.password, crate::testutil::PASSWORD, "Kennwort bleibt");
        assert!(l.error.is_some());
        let code = crate::otp::current_code(&secret).unwrap();
        let wrong = format!("{}{}", if code.starts_with('1') { '2' } else { '1' }, &code[1..]);
        app.login.as_mut().unwrap().otp = wrong;
        app.login_submit_blocking();
        let l = app.login.as_ref().unwrap();
        assert!(l.otp.is_empty() && l.need_otp, "nur das OTP-Feld geleert");
        assert_eq!(l.password, crate::testutil::PASSWORD);
        app.login.as_mut().unwrap().otp = code;
        app.login_submit_blocking();
        assert!(app.db_ready(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Server-Datenbank, gemerkt, OTP am Server, kein Ticket: der Start zeigt den
    /// Anmeldebildschirm, der nur den Code will (gemerkter Schlüssel). Mit dem Code ist sie offen,
    /// das Ticket steht danach gemerkt in `remember.json` (nicht in `databases.json`), und der
    /// nächste Start öffnet ohne Code.
    #[test]
    fn remembered_server_login_asks_only_for_code() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, true);
        let id = app.db.file().unwrap().db_id();
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "admin");
        app.db.file().unwrap().set_own_otp(&pw(crate::testutil::PASSWORD), Some(&secret), None).unwrap();
        assert!(app.entry_ticket(0).is_none());
        drop(app);
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        let l = app.login.as_ref().expect("Anmeldebildschirm");
        assert!(l.need_otp && l.kek.is_some() && l.password.is_empty(), "nur der Code fehlt");
        assert_eq!(l.error.as_deref(), Some("Bitte den OTP-Code eingeben."));
        assert!(!app.db_ready());
        app.login.as_mut().unwrap().otp = crate::otp::current_code(&secret).unwrap();
        app.login_submit_blocking();
        assert!(app.db_ready() && app.login.is_none(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        let ticket = remembered_ticket(&id).expect("Ticket gemerkt");
        assert!(!reg_text().contains(&ticket), "nicht in databases.json");
        drop(app);
        // Neustart: gemerkter Schlüssel und gemerktes Ticket, kein Code nötig
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(app.db_ready() && app.login.is_none(), "ohne Code offen: {:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gemerktes OTP-Ticket von Datenbank `db_id` und Konto `admin`.
    fn remembered_ticket(db_id: &str) -> Option<String> {
        crate::dbfile::remember::Remembered::load().ticket(db_id, "admin")
    }

    /// Inhalt von `databases.json` im Testordner.
    fn reg_text() -> String {
        std::fs::read_to_string(test_dir().join(crate::dbreg::FILE)).unwrap_or_default()
    }

    /// OTP an einer Server-Datenbank, angemeldet ohne "Auf diesem PC merken": das Ticket gilt nur
    /// für die Sitzung, auf der Platte steht es nirgends. Der Neustart fragt deshalb wieder nach
    /// dem Code.
    #[test]
    fn otp_ticket_without_remember_stays_in_memory() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        let id = app.db.file().unwrap().db_id();
        let mut d = SecurityDlg::new(&app, false);
        d.password = crate::testutil::PASSWORD.into();
        d.start_otp();
        let secret = d.pending.clone().unwrap().0;
        d.code = crate::otp::current_code(&secret).unwrap();
        d.confirm_otp(&mut app);
        assert!(d.error.is_none(), "{:?}", d.error);
        let ticket = app.entry_ticket(0).expect("Ticket für die Sitzung");
        assert!(remembered_ticket(&id).is_none(), "nicht in remember.json");
        assert!(!reg_text().contains(&ticket), "nicht in databases.json");
        let remember_dir = test_dir().join(crate::testutil::REMEMBER_DIR);
        let remember = std::fs::read_to_string(remember_dir.join(crate::dbfile::remember::FILE)).unwrap_or_default();
        assert!(!remember.contains("tickets"), "{remember}");
        drop(app);
        let mut app = test_app();
        assert!(app.entry_ticket(0).is_none(), "nach dem Neustart kein Ticket");
        let l = app.login.as_mut().expect("Anmeldebildschirm");
        l.password = crate::testutil::PASSWORD.into();
        app.login_submit_blocking();
        let l = app.login.as_ref().expect("fragt nach dem Code");
        assert!(l.need_otp && !app.db_ready());
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gemerkt mit Ticket, dann mit Kennwort und abgewähltem "Auf diesem PC merken" angemeldet:
    /// Schlüssel und Ticket sind aus `remember.json` weg, für die Sitzung gilt das Ticket weiter.
    #[test]
    fn untick_remember_forgets_ticket() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, true);
        let id = app.db.file().unwrap().db_id();
        let mut d = SecurityDlg::new(&app, false);
        d.password = crate::testutil::PASSWORD.into();
        d.start_otp();
        let secret = d.pending.clone().unwrap().0;
        d.code = crate::otp::current_code(&secret).unwrap();
        d.confirm_otp(&mut app);
        assert!(d.error.is_none(), "{:?}", d.error);
        assert!(remembered_ticket(&id).is_some());
        drop(app);
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(app.db_ready(), "gemerkt offen");
        // Die offene Cache-Kopie ließe sich nicht ersetzen: erst schließen, dann neu anmelden
        app.close_db();
        app.begin_login(0);
        let l = app.login.as_mut().unwrap();
        assert!(l.remember);
        l.password = crate::testutil::PASSWORD.into();
        l.remember = false;
        app.login_submit_blocking();
        assert!(app.db_ready(), "mit Ticket ohne Code: {:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert!(!remembered(&id) && remembered_ticket(&id).is_none(), "Schlüssel und Ticket vergessen");
        assert!(app.entry_ticket(0).is_some(), "für die Sitzung bleibt es");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Inhalt von `remember.json` im Testordner, leer ohne Datei.
    fn remember_text() -> String {
        std::fs::read_to_string(test_dir().join(crate::testutil::REMEMBER_DIR).join(crate::dbfile::remember::FILE)).unwrap_or_default()
    }

    /// Sicherheit > "Anmeldung merken" abgeschaltet: Schlüssel weg aus `remember.json`, die Liste
    /// führt die Datenbank nicht mehr als gemerkt, der nächste Start zeigt den Anmeldebildschirm.
    /// Die Sperre bleibt, wie sie war.
    #[test]
    fn remember_toggle_off_shows_login_next_start() {
        let (app, _g) = test_app_with_data_dir();
        drop(app);
        let mut app = test_app();
        let l = app.login.as_mut().expect("Anmeldebildschirm");
        l.password = crate::testutil::PASSWORD.into();
        l.remember = true;
        app.login_submit_blocking();
        assert!(app.db_ready());
        let id = app.db.file().unwrap().db_id();
        assert!(remembered(&id) && app.is_remembered() && app.can_toggle_remember());
        let locked = app.db_reg.locked.clone();
        app.set_remember_here(false);
        assert!(!app.is_remembered() && !remembered(&id));
        assert!(!remember_text().contains(&id), "{}", remember_text());
        assert!(app.status.contains("Anmeldung auf diesem PC vergessen"), "{}", app.status);
        assert_eq!(app.db_reg.locked, locked, "Sperre unverändert");
        assert!(app.db_ready() && !app.locked, "offen bleibt sie");
        let reg = crate::dbreg::Registry::load(&test_dir());
        assert_eq!(reg.list[0].remembered_id, None);
        drop(app);
        let app = test_app();
        assert!(app.login.is_some() && !app.db_ready(), "Anmeldebildschirm statt gemerkt offen");
        assert!(!app.login.as_ref().unwrap().remember, "Kästchen aus");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Sicherheit > "Anmeldung merken" eingeschaltet (angemeldet ohne Merken): der nächste Start
    /// öffnet ohne Anmeldebildschirm.
    #[test]
    fn remember_toggle_on_opens_next_start() {
        let (mut app, _g) = test_app_with_data_dir();
        let id = app.db.file().unwrap().db_id();
        assert!(!app.is_remembered() && !remembered(&id) && app.can_toggle_remember());
        let locked = app.db_reg.locked.clone();
        app.set_remember_here(true);
        assert!(app.is_remembered() && remembered(&id));
        assert!(app.status.contains("Anmeldung auf diesem PC gemerkt"), "{}", app.status);
        assert!(!app.status.contains("Schlüsseldatei"), "ohne Schlüsseldatei kein Hinweis: {}", app.status);
        assert_eq!(app.db_reg.locked, locked, "Sperre unverändert");
        let reg = crate::dbreg::Registry::load(&test_dir());
        assert_eq!(reg.list[0].remembered_id.as_deref(), Some(id.as_str()));
        drop(app);
        let app = test_app();
        assert!(app.db_ready() && app.login.is_none(), "gemerkt offen: {:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Konto mit Schlüsseldatei: das Einschalten sagt dazu, dass sie an diesem PC nicht mehr
    /// gebraucht wird.
    #[test]
    fn remember_toggle_on_keyfile_hint() {
        let (mut app, _g) = test_app_with_data_dir();
        let key = test_dir().join("admin.key");
        app.create_db(&NewDb { keyfile: Some(key), create_keyfile: true, ..new_db_req("kf.rdpdb") }).unwrap();
        assert!(!app.is_remembered());
        app.set_remember_here(true);
        assert!(app.is_remembered());
        assert!(app.status.contains(crate::dialogs::database::keyfile_remember_hint()), "{}", app.status);
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Ohne angemeldete Datenbank, gesperrt oder im Bildschirmfoto-Modus schaltet der Eintrag
    /// nichts: im Foto-Modus bleibt `remember.json` unberührt.
    #[test]
    fn remember_toggle_needs_open_db() {
        let (mut app, _g) = test_app_with_data_dir();
        let id = app.db.file().unwrap().db_id();
        app.lock();
        assert!(!app.can_toggle_remember(), "gesperrt");
        app.set_remember_here(true);
        assert!(!remembered(&id));
        assert!(app.unlock(&pw(crate::testutil::PASSWORD)));
        app.screenshot = Some(ScreenshotJob { path: test_dir().join("foto.png"), ..Default::default() });
        app.set_remember_here(true);
        assert!(!remembered(&id) && remember_text().is_empty(), "Foto-Modus schreibt nichts");
        app.screenshot = None;
        app.close_db();
        assert!(!app.can_toggle_remember(), "ohne Datenbank");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Server-Datenbank mit OTP, angemeldet ohne Merken: das Einschalten merkt neben dem
    /// Schlüssel auch das Ticket der Sitzung, der Neustart öffnet ohne Code. Das Abschalten nimmt
    /// beides aus `remember.json`, für die Sitzung bleibt das Ticket.
    #[test]
    fn remember_toggle_keeps_otp_ticket() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        let id = app.db.file().unwrap().db_id();
        let mut d = SecurityDlg::new(&app, false);
        d.password = crate::testutil::PASSWORD.into();
        d.start_otp();
        let secret = d.pending.clone().unwrap().0;
        d.code = crate::otp::current_code(&secret).unwrap();
        d.confirm_otp(&mut app);
        assert!(d.error.is_none(), "{:?}", d.error);
        let ticket = app.entry_ticket(0).expect("Ticket für die Sitzung");
        assert!(remembered_ticket(&id).is_none());
        app.set_remember_here(true);
        assert!(remembered(&id));
        assert_eq!(remembered_ticket(&id).as_deref(), Some(ticket.as_str()), "Ticket gemerkt");
        drop(app);
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(app.db_ready() && app.login.is_none(), "ohne Code offen: {:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        app.set_remember_here(false);
        assert!(!remembered(&id) && remembered_ticket(&id).is_none(), "Schlüssel und Ticket vergessen");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gemerkt, OTP am Server, kein Ticket: derselbe Code ein zweites Mal ("schon benutzt") lässt
    /// den gemerkten Schlüssel stehen, es fehlt nur ein neuer Code, kein Kennwort.
    #[test]
    fn used_otp_code_keeps_remembered_key() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, true);
        let id = app.db.file().unwrap().db_id();
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "admin");
        app.db.file().unwrap().set_own_otp(&pw(crate::testutil::PASSWORD), Some(&secret), None).unwrap();
        drop(app);
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        let code = crate::otp::current_code(&secret).unwrap();
        app.login.as_mut().expect("Anmeldebildschirm").otp = code.clone();
        app.login_submit_blocking();
        assert!(app.db_ready(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        drop(app);
        // Ticket weg (wie nach 7 Tagen), dann noch einmal derselbe Code
        let mut r = crate::dbfile::remember::Remembered::load();
        assert!(r.set_ticket(&id, "admin", None));
        r.save().unwrap();
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(app.login.as_ref().is_some_and(|l| l.need_otp && l.kek.is_some()));
        app.login.as_mut().unwrap().otp = code;
        app.login_submit_blocking();
        let l = app.login.as_ref().expect("noch nicht angemeldet");
        assert!(l.error.as_deref().is_some_and(|e| e.contains("schon benutzt")), "{:?}", l.error);
        assert!(l.kek.is_some() && l.need_otp && l.otp.is_empty() && l.password.is_empty(), "nur ein neuer Code fehlt");
        assert!(remembered(&id), "gemerkter Schlüssel bleibt");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Text des zuletzt geöffneten Meldungsfensters.
    fn last_msg(app: &mut App) -> String {
        app.new_dialogs.iter_mut().rev().find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<MsgBox>()).map(|m| m.text.clone())).unwrap_or_default()
    }

    /// Lehnt der Server die Neuanmeldung während des Betriebs mit `BadLogin` ab (Kennwort auf
    /// einem anderen PC geändert oder zurückgesetzt), geht die Datenbank zu und die Meldung sagt
    /// das, nicht "Kennwort falsch".
    #[test]
    fn lost_after_password_change_elsewhere_says_so() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        let url = app.db.remote().unwrap().url();
        app.new_dialogs.clear();
        app.handle_poll(crate::store::Poll::Lost(Kind::BadLogin.into()), &url);
        assert!(app.no_db(), "geschlossen");
        let text = last_msg(&mut app);
        assert!(text.contains(password_changed_text()) && !text.contains(Fault::from(Kind::BadLogin).as_str()), "{text}");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Kennwortwechsel an einer Server-Datenbank scheitert: riss die Verbindung ab, kann das neue
    /// Kennwort schon gelten (Hinweis); sicher nicht angekommen oder abgelehnt, kein Hinweis.
    #[test]
    fn password_change_failure_hints_when_unclear() {
        let hint = "womöglich schon übernommen";
        let cut = Fault::new(Kind::Offline, "Keine Verbindung zum Server https://srv:8444: Zeitüberschreitung");
        assert!(password_change_failed(cut.clone(), true, false).contains(hint));
        assert!(!password_change_failed(cut, false, false).contains(hint), "Datei: nie");
        for sure in [Kind::ReadOnly, Kind::WrongPassword, Kind::Changed, Kind::Blocked].map(Fault::from).into_iter().chain([Fault::new(Kind::Rejected, "nein")]) {
            assert_eq!(password_change_failed(sure.clone(), true, false), sure.text, "kein Hinweis");
        }
        assert_eq!(password_change_failed(Kind::BadLogin.into(), true, false), "Das aktuelle Kennwort stimmt nicht.");
    }

    // ---- Konten: Anmeldung absichern, Benutzerverwaltung ---------------------------------

    use crate::dialogs::{accounts::SecurityDlg, users::UsersDlg};

    /// Offener oder neuer `SecurityDlg`, falls einer da ist.
    fn find_security(app: &mut App) -> Option<&mut SecurityDlg> {
        app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<SecurityDlg>()))
    }

    /// Der Administrator verlangt OTP für `leser`: nach dessen Anmeldung und Pflichtwechsel ist
    /// "Anmeldung absichern" erzwungen offen, die Startaktionen warten. Mit eingerichtetem OTP geht
    /// es weiter.
    #[test]
    fn required_factor_forces_security_dialog() {
        use crate::dbfile::file::{Required, Role};
        let (app, _g) = test_app_with_data_dir();
        app.db.file().unwrap().add_user("leser", "Leser", Role::Reader, Required { otp: true, keyfile: false }, START).unwrap();
        drop(app);
        let mut app = test_app();
        login_as_leser(&mut app, START);
        assert!(find_security(&mut app).is_none(), "erst der Pflichtwechsel");
        let mut d = take_changepw(&mut app);
        let c = changepw(&mut d);
        c.old = START.into();
        c.new = NEU.into();
        c.new2 = NEU.into();
        assert!(!c.submit(&mut app));
        assert!(!app.start_done, "Startaktionen warten auf OTP");
        assert!(find_security(&mut app).is_some(), "Anmeldung absichern offen");
        assert_eq!(app.new_dialogs.len(), 1, "genau ein Dialog");
        let mut boxed = app.new_dialogs.pop().unwrap();
        let s = boxed.as_any().and_then(|a| a.downcast_mut::<SecurityDlg>()).unwrap();
        assert!(s.forced);
        assert_eq!(s.password, NEU, "Kennwort vorbelegt");
        assert!(s.finish(&mut app), "Weiter geht erst ohne Lücke");
        s.start_otp();
        let secret = s.pending.clone().unwrap().0;
        s.code = crate::otp::current_code(&secret).unwrap();
        s.confirm_otp(&mut app);
        assert!(s.error.is_none(), "{:?}", s.error);
        assert!(app.db.file().unwrap().me().otp);
        assert!(!s.finish(&mut app), "jetzt geht Weiter");
        assert!(app.start_done, "Startaktionen nachgeholt");
        // Die nächste Anmeldung bringt den Dialog nicht wieder
        drop(app);
        let mut app = test_app();
        let l = app.login.as_mut().unwrap();
        l.user = "leser".into();
        l.password = NEU.into();
        l.otp = crate::otp::current_code(&secret).unwrap();
        app.login_submit_blocking();
        assert!(app.db_ready(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert!(find_security(&mut app).is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Gemerkt angemeldet, dann über "Anmeldung absichern" eine Schlüsseldatei eingerichtet:
    /// `remember.json` bekommt den neuen Schlüssel, die Liste den Pfad, der Neustart öffnet ohne
    /// Anmeldebildschirm. Ohne Kennwort geht nichts.
    #[test]
    fn keyfile_change_refreshes_remembered_key() {
        let (mut app, _g) = test_app_with_data_dir();
        app.create_db(&NewDb { remember: true, ..new_db_req("merk.rdpdb") }).unwrap();
        let id = app.db.file().unwrap().db_id();
        let key = test_dir().join("admin.key");
        crate::dbfile::file::create_keyfile(&key).unwrap();
        let mut d = SecurityDlg::new(&app, false);
        assert!(d.remembered, "Hinweis: an diesem PC nicht gebraucht");
        d.use_keyfile(&mut app, &key);
        assert!(d.error.is_some(), "ohne Kennwort");
        assert!(!app.db.file().unwrap().me().uses_keyfile);
        d.password = "pw-test-1".into();
        d.use_keyfile(&mut app, &key);
        assert!(d.error.is_none(), "{:?}", d.error);
        assert!(app.db.file().unwrap().me().uses_keyfile);
        assert_eq!(app.db_reg.list[app.db_reg.active].keyfile, key.display().to_string());
        assert!(remembered(&id));
        drop(app);
        let app = test_app();
        assert!(app.db_ready() && app.login.is_none(), "ohne Anmeldung offen: {:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        let ops = app.db.file().unwrap();
        assert!(!ops.check_password(&pw("pw-test-1")), "Kennwort allein reicht nicht mehr");
        let with_key = crate::dbfile::file::Login { password: "pw-test-1".into(), keyfile: Some(crate::dbfile::file::keyfile_hash(&key).unwrap()), ..Default::default() };
        assert!(ops.check_password(&with_key));
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// "Neu erzeugen…" überschreibt nie die bisherige Schlüsseldatei (ohne sie ließe sich das
    /// Konto nirgends mehr mit Kennwort öffnen), und ein falsches Kennwort hinterlässt keine Datei.
    #[test]
    fn new_keyfile_never_overwrites_current() {
        let (mut app, _g) = test_app_with_data_dir();
        let dir = test_dir().join("schluessel");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("admin.key");
        crate::dbfile::file::create_keyfile(&old).unwrap();
        let mut d = SecurityDlg::new(&app, false);
        d.password = "pw-test-1".into();
        d.use_keyfile(&mut app, &old);
        assert!(d.error.is_none(), "{:?}", d.error);
        let bytes = std::fs::read(&old).unwrap();
        let with = |p: &std::path::Path| crate::dbfile::file::Login { password: "pw-test-1".into(), keyfile: Some(crate::dbfile::file::keyfile_hash(p).unwrap()), ..Default::default() };
        // Gleiche Datei, auch anders geschrieben: abgelehnt, Datei unverändert
        for target in [old.clone(), std::path::PathBuf::from(old.display().to_string().to_uppercase())] {
            d.create_keyfile(&mut app, &target);
            assert!(d.error.is_some(), "abgelehnt: {}", target.display());
            assert_eq!(std::fs::read(&old).unwrap(), bytes, "bisherige Datei unverändert");
        }
        assert!(app.db.file().unwrap().check_password(&with(&old)));
        // Falsches Kennwort: keine neue Datei, auch kein Zwischenstand
        let new = dir.join("neu.key");
        d.password = "falsch".into();
        d.create_keyfile(&mut app, &new);
        assert!(d.error.is_some());
        let files = |dir: &std::path::Path| std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect::<Vec<_>>();
        assert_eq!(files(&dir), ["admin.key"]);
        assert_eq!(std::fs::read(&old).unwrap(), bytes);
        // Richtig: neue Datei unter ihrem Namen, eingerichtet, Eintrag zeigt dorthin
        d.password = "pw-test-1".into();
        d.create_keyfile(&mut app, &new);
        assert!(d.error.is_none(), "{:?}", d.error);
        let mut got = files(&dir);
        got.sort();
        assert_eq!(got, ["admin.key", "neu.key"], "kein Zwischenname übrig");
        assert!(app.db.file().unwrap().check_password(&with(&new)));
        assert!(!app.db.file().unwrap().check_password(&with(&old)));
        assert_eq!(app.db_reg.list[app.db_reg.active].keyfile, new.display().to_string());
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Offline angemeldet (Cache-Kopie), der Administrator verlangt OTP: einrichten geht nicht,
    /// also nicht erzwungen. Ist der Server wieder da, kommt "Anmeldung absichern" erzwungen, und
    /// eine weitere Prüfung bringt keinen zweiten Dialog.
    #[test]
    fn back_online_forces_security_dialog() {
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, true);
        let me = app.db.file().unwrap().me();
        app.db.file().unwrap().update_user(&me.id, &me.display_name, me.role, crate::dbfile::file::AccountState::Active, crate::dbfile::file::Required { otp: true, keyfile: false }).unwrap();
        app.new_dialogs.clear();
        drop(app);
        srv.stop();
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(app.db_ready() && is_offline(&app), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        assert_eq!(app.missing_factors(), ["OTP"]);
        assert!(find_security(&mut app).is_none() && !app.setup_pending(), "offline nicht erzwungen");
        srv.restart();
        poll_until(&mut app, |a| !is_offline(a));
        assert!(app.setup_pending());
        assert!(find_security(&mut app).is_some_and(|s| s.forced), "jetzt erzwungen");
        // Noch einmal geprüft (etwa nach dem nächsten Aussetzer): es bleibt bei einem Dialog
        let mut opened = std::mem::take(&mut app.new_dialogs);
        app.dialogs.append(&mut opened);
        app.enforce_factors(None);
        let n = app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).filter(|d| d.enforces_factors()).count();
        assert_eq!(n, 1);
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// OTP über "Anmeldung absichern" an einer Server-Datenbank: mit dem bestätigten Code holt das
    /// Programm ein Ticket und merkt es neben dem Schlüssel. Der Neustart öffnet gemerkt ohne Code.
    #[test]
    fn security_otp_on_server_stores_ticket() {
        let (mut app, srv, _g) = server_app(false);
        server_login(&mut app, 0, true);
        let id = app.db.file().unwrap().db_id();
        let mut d = SecurityDlg::new(&app, false);
        d.password = crate::testutil::PASSWORD.into();
        d.start_otp();
        let secret = d.pending.clone().unwrap().0;
        d.code = crate::otp::current_code(&secret).unwrap();
        d.confirm_otp(&mut app);
        assert!(d.error.is_none(), "{:?}", d.error);
        let ticket = app.entry_ticket(0).expect("Ticket für die Sitzung");
        assert_eq!(remembered_ticket(&id), Some(ticket.clone()), "gemerkt in remember.json");
        assert!(!reg_text().contains(&ticket), "nicht in databases.json");
        drop(app);
        let mut app = test_app();
        crate::testutil::wait_login(&mut app);
        assert!(app.db_ready() && app.login.is_none(), "ohne Code offen: {:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// "Benutzer anlegen": der Hinweis nennt das 14-stellige Startkennwort einmal, danach steht ein
    /// neues im Feld. In der Datei steht es nirgends im Klartext.
    #[test]
    fn new_user_shows_start_password_once() {
        let (mut app, _g) = test_app_with_data_dir();
        let mut d = UsersDlg::new(&app);
        assert!(d.file_only, "Datei ohne Server: Hinweis");
        let start = d.n_pw.clone();
        assert_eq!(start.chars().count(), 14);
        d.n_user = "neu".into();
        d.n_display = "Neu".into();
        d.add_user(&mut app);
        assert!(d.error.is_none(), "{:?}", d.error);
        let info = d.info.clone().unwrap();
        assert!(info.contains(&start), "{info}");
        assert_ne!(d.n_pw, start, "nur einmal angezeigt");
        assert!(d.n_user.is_empty());
        let u = app.db.file().unwrap().users().into_iter().find(|u| u.username == "neu").expect("angelegt");
        assert!(u.must_change && u.role == crate::dbfile::file::Role::Reader, "Vorgabe Leser");
        let path = app.db.file().unwrap().path().to_path_buf();
        app.db.checkpoint();
        for p in [path.clone(), path.with_extension("rdpdb-wal")] {
            if let Ok(bytes) = std::fs::read(&p) {
                assert!(!bytes.windows(start.len()).any(|w| w == start.as_bytes()), "Klartext in {}", p.display());
            }
        }
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Hat ein anderer Administrator ein Konto oder einen Ordnerschutz geändert, während der Dialog
    /// offen war, überschreibt "Speichern" das nicht mit dem alten Stand, sondern zeigt den neuen.
    #[test]
    fn stale_admin_dialogs_do_not_undo() {
        use crate::dbfile::file::{AccountState, Required, Role};
        let (mut app, _g) = test_app_with_data_dir();
        let o = app.db.file().unwrap();
        for n in ["anna", "bert"] {
            o.add_user(n, n, Role::Editor, Required::default(), START).unwrap();
        }
        let id = |app: &App, n: &str| app.db.file().unwrap().users().into_iter().find(|u| u.username == n).unwrap().id;
        let (anna, me) = (id(&app, "anna"), app.db.file().unwrap().me().id);
        // Konto: gesperrt und herabgestuft, während der Dialog den alten Stand zeigt
        let mut d = UsersDlg::new(&app);
        d.select(&anna);
        app.db.file().unwrap().update_user(&anna, "anna", Role::Reader, AccountState::Blocked, Required::default()).unwrap();
        d.e_display = "Anna Neu".into();
        d.save(&mut app);
        assert_eq!(d.error, Some(crate::dbfile::accounts::changed_meanwhile().text));
        let u = app.db.file().unwrap().users().into_iter().find(|u| u.id == anna).unwrap();
        assert!(u.role == Role::Reader && u.state == AccountState::Blocked && u.display_name == "anna");
        // Der Dialog zeigt den neuen Stand, der zweite Versuch gilt
        assert!(d.e_role == Role::Reader);
        d.e_display = "Anna Neu".into();
        d.save(&mut app);
        assert!(d.error.is_none(), "{:?}", d.error);
        let u = app.db.file().unwrap().users().into_iter().find(|u| u.id == anna).unwrap();
        assert!(u.state == AccountState::Blocked && u.display_name == "Anna Neu");
        // Ordner: inzwischen geschützt
        let f = Folder::new(ROOT_FOLDER, "Kunden");
        app.save_folder(f.clone());
        let mut d = crate::dialogs::access::AccessDlg::new(&app, &f.id);
        app.db.file().unwrap().set_folder_access(&f.id, true, vec![(me, true)]).unwrap();
        assert!(!d.restricted && !d.save(&mut app));
        assert_eq!(d.error, Some(crate::dbfile::accounts::changed_meanwhile().text));
        assert!(app.db.file().unwrap().folder_access(&f.id).unwrap().restricted, "Schutz bleibt");
        assert!(d.restricted, "neuer Stand im Dialog");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Auswahl ändern, Kennwort zurücksetzen (neues Startkennwort im Hinweis), sperren,
    /// entfernen mit Rückfrage. Das eigene Konto lässt sich weder sperren noch zurücksetzen.
    #[test]
    fn users_dialog_edits_accounts() {
        use crate::dbfile::file::{Required, Role};
        let (mut app, _g) = test_app_with_data_dir();
        app.db.file().unwrap().add_user("leser", "Leser", Role::Reader, Required::default(), START).unwrap();
        let mut d = UsersDlg::new(&app);
        let me = app.db.file().unwrap().me().id;
        d.select(&me);
        d.reset_password(&mut app);
        assert!(d.error.is_some(), "nicht für sich selbst");
        let id = d.users.iter().find(|u| u.username == "leser").unwrap().id.clone();
        d.select(&id);
        d.e_role = Role::Editor;
        d.e_required = Required { otp: false, keyfile: true };
        d.save(&mut app);
        assert!(d.error.is_none(), "{:?}", d.error);
        let u = app.db.file().unwrap().users().into_iter().find(|u| u.id == id).unwrap();
        assert!(u.role == Role::Editor && u.required.keyfile);
        d.reset_password(&mut app);
        assert!(d.info.as_deref() == Some(t("Gespeichert.", "Saved.")), "ohne Rückfrage nichts");
        d.ask_reset();
        d.reset_password(&mut app);
        assert!(d.error.is_none() && d.confirm_reset.is_none(), "{:?}", d.error);
        let info = d.info.clone().unwrap();
        let pw_new = info.split_whitespace().find(|w| w.chars().count() == 14 && w.chars().all(|c| c.is_ascii_alphanumeric())).expect("Startkennwort im Hinweis");
        assert!(crate::dbfile::file::DbFile::open(app.db.file().unwrap().path(), "leser", &pw(pw_new)).is_ok());
        // Entfernen nur gesperrt und erst nach der Rückfrage
        d.remove(&mut app);
        assert!(d.error.is_some(), "aktiv: nicht entfernen");
        d.e_state = crate::dbfile::file::AccountState::Blocked;
        d.save(&mut app);
        d.ask_remove();
        assert!(d.confirm_remove.is_some());
        d.remove(&mut app);
        assert!(d.error.is_none(), "{:?}", d.error);
        assert!(!app.db.file().unwrap().users().iter().any(|u| u.username == "leser"), "entfernt");
        drop(app);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    // ---- Rollen in der Oberfläche ------------------------------------------------

    /// Demo-Datenbank wie für Fotos, angemeldet als `user` (`None`: Administrator), im Datenordner
    /// des Tests. Die Sperre gilt, solange der Test die Rückgabe hält. Sie steht vorn: so fällt sie
    /// erst nach der App weg, deren Demo-Datei (Name nach Prozessnummer) sonst schon der nächste
    /// Test anlegt, bevor diese App sie beim Fallenlassen löscht.
    fn demo_app(user: Option<&str>) -> (std::sync::MutexGuard<'static, ()>, App) {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &dir);
        std::env::set_var("REMOTEJECT_REMEMBER_DIR", dir.join(crate::testutil::REMEMBER_DIR));
        let app = App::demo_as(&egui::Context::default(), dir.join("demo.png"), user);
        assert!(app.db_ready(), "Demo offen");
        (g, app)
    }

    /// Ein Bild der Oberfläche samt Dialogen mit diesen Eingaben; sichtbare Bedienelemente als
    /// (Beschriftung, ausgegraut, Fläche).
    pub(crate) fn ui_frame(app: &mut App, events: Vec<egui::Event>) -> Vec<(String, bool, egui::Rect)> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            crate::mainui::ui(app, ui);
            app.run_dialogs(ui.ctx());
        });
        out.textures_delta.clear();
        let Some(upd) = out.platform_output.accesskit_update else { return Vec::new() };
        upd.nodes
            .iter()
            .filter_map(|(_, n)| {
                let b = n.bounds().filter(|b| b.x1 - b.x0 > 1.0)?;
                // Untermenüs tragen Leerzeichen vor dem Namen (Platz fürs Symbol)
                let label = n.label().or(n.value())?.trim().to_string();
                Some((label, n.is_disabled(), egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))))
            })
            .collect()
    }

    /// Haken-Zustand der Bedienelemente mit dieser Beschriftung (`None`: kein Kontrollkästchen),
    /// mit linker Kante, nach einem Bild der Oberfläche.
    fn ui_toggled(app: &mut App, label: &str) -> Vec<(Option<bool>, f32)> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            crate::mainui::ui(app, ui);
            app.run_dialogs(ui.ctx());
        });
        out.textures_delta.clear();
        let Some(upd) = out.platform_output.accesskit_update else { return Vec::new() };
        upd.nodes
            .iter()
            .filter(|(_, n)| n.label().or(n.value()).is_some_and(|l| l.trim() == label))
            .filter_map(|(_, n)| n.bounds().map(|b| (n.toggled().map(|t| t == egui::accesskit::Toggled::True), b.x0 as f32)))
            .collect()
    }

    /// Ausgegraut? `None`, wenn nichts Sichtbares so heißt.
    pub(crate) fn item_disabled(items: &[(String, bool, egui::Rect)], label: &str) -> Option<bool> {
        items.iter().find(|(l, _, _)| l == label).map(|(_, d, _)| *d)
    }

    /// Klick (`button`) auf das Element mit dieser Beschriftung; danach die sichtbaren Elemente.
    pub(crate) fn click_on(app: &mut App, label: &str, button: egui::PointerButton) -> Vec<(String, bool, egui::Rect)> {
        let p = settled(app).into_iter().find(|(l, _, _)| l == label).map(|(_, _, r)| r.center()).unwrap_or_else(|| panic!("{label} nicht sichtbar"));
        click_at(app, p, button)
    }

    /// Linksklick auf `label` in der Zeile von `beside`, wenn es die Beschriftung mehrfach gibt (die Reihenfolge der
    /// Elemente ist zufällig).
    fn click_beside(app: &mut App, label: &str, beside: &str) -> Vec<(String, bool, egui::Rect)> {
        let items = settled(app);
        let row = items.iter().find(|(l, _, _)| l == beside).unwrap_or_else(|| panic!("{beside} nicht sichtbar")).2.center().y;
        let p = items.iter().find(|(l, _, r)| l == label && (r.center().y - row).abs() < 4.0).unwrap_or_else(|| panic!("{label} nicht neben {beside}: {items:?}")).2.center();
        click_at(app, p, egui::PointerButton::Primary)
    }

    fn click_at(app: &mut App, p: egui::Pos2, button: egui::PointerButton) -> Vec<(String, bool, egui::Rect)> {
        ui_frame(app, vec![egui::Event::PointerMoved(p)]);
        ui_frame(app, vec![egui::Event::PointerButton { pos: p, button, pressed: true, modifiers: egui::Modifiers::NONE }]);
        ui_frame(app, vec![egui::Event::PointerButton { pos: p, button, pressed: false, modifiers: egui::Modifiers::NONE }]);
        ui_frame(app, Vec::new());
        ui_frame(app, Vec::new())
    }

    fn right_click(app: &mut App, label: &str) -> Vec<(String, bool, egui::Rect)> {
        click_on(app, label, egui::PointerButton::Secondary)
    }

    /// RDP-Sitzung über das Steuerelement im Tab, ohne Verbindung (im Test legt `RdpAx` kein
    /// Steuerelement an); ihr Tab ist aktiv.
    #[cfg(windows)]
    fn rdp_tab_session(app: &mut App) -> u64 {
        let c = app.conns.iter().find(|c| !c.deleted && c.protocol == Protocol::Rdp).cloned().expect("RDP-Verbindung in der Demo");
        let mut spec = app.build_spec(&c, None);
        spec.name = "Fensterprobe".into();
        spec.settings = ProtoSettings::Rdp(RdpSettings { display: RdpDisplay::Tab, ..Default::default() });
        let id = app.sessions.start(spec, false).expect("Start");
        app.tabs.push(Tab::Session { id });
        app.active_tab = app.tabs.len() - 1;
        id
    }

    /// Einfacher Linksklick im Baum auf eine offene Verbindung holt ihren Tab nach vorn, ein
    /// Rechtsklick (Kontextmenü) nicht.
    #[cfg(windows)]
    #[test]
    fn tree_click_shows_open_connection() {
        let (_g, mut app) = demo_app(None);
        // Zwei im Baum sichtbare RDP-Verbindungen der Demo, beide als Sitzung im Tab ohne Verbindung
        let by_name = |app: &App, n: &str| app.conns.iter().find(|c| !c.deleted && c.name == n).cloned().unwrap_or_else(|| panic!("{n} in der Demo"));
        let shown = by_name(&app, "W11-PC");
        let other = by_name(&app, "DC-01");
        let mut open = |app: &mut App, c: &Connection, title: &str| {
            let mut spec = app.build_spec(c, None);
            spec.name = title.into();
            spec.settings = ProtoSettings::Rdp(RdpSettings { display: RdpDisplay::Tab, ..Default::default() });
            let id = app.sessions.start(spec, false).expect("Start");
            app.tabs.push(Tab::Session { id });
            app.active_tab = app.tabs.len() - 1;
            app.active_tab
        };
        let first = open(&mut app, &shown, "Erste");
        let second = open(&mut app, &other, "Zweite");
        assert_ne!(first, second);
        right_click(&mut app, &shown.name);
        assert_eq!(app.active_tab, second, "Rechtsklick wechselt nicht");
        ui_frame(&mut app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        click_on(&mut app, &shown.name, egui::PointerButton::Primary);
        assert_eq!(app.active_tab, first, "Linksklick zeigt die offene Verbindung");
        click_on(&mut app, &other.name, egui::PointerButton::Primary);
        assert_eq!(app.active_tab, second, "und zurück");
    }

    /// Das Kontextmenü des Tabs einer RDP-Sitzung über das Steuerelement bietet "Als eigenes
    /// Fenster lösen", mit `AllowEndUserDocking = False` nicht.
    #[cfg(windows)]
    #[test]
    fn rdp_tab_menu_offers_undock() {
        let (_g, mut app) = demo_app(None);
        app.set_cfg_bool("AllowEndUserDocking", true);
        let id = rdp_tab_session(&mut app);
        let items = right_click(&mut app, "Fensterprobe");
        assert!(items.iter().any(|(l, _, _)| l == "Schließen"), "Menü offen");
        assert!(items.iter().any(|(l, _, _)| l == "Als eigenes Fenster lösen"), "Lösen angeboten");
        assert!(!items.iter().any(|(l, _, _)| l == "In Tab zurückholen"), "nicht gelöst");
        ui_frame(&mut app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);

        // Art "Vollbild" zurück im Tab: lösen wie jede andere (das Vollbild stellt das Sitzungsfenster)
        if let Some(s) = app.sessions.get_mut(id) {
            s.spec.settings = ProtoSettings::Rdp(RdpSettings { display: RdpDisplay::Fullscreen, ..Default::default() });
        }
        let items = right_click(&mut app, "Fensterprobe");
        assert!(items.iter().any(|(l, _, _)| l == "Schließen"), "Menü offen");
        assert!(items.iter().any(|(l, _, _)| l == "Als eigenes Fenster lösen"), "Art Vollbild im Tab: Lösen angeboten");
        ui_frame(&mut app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        if let Some(s) = app.sessions.get_mut(id) {
            s.spec.settings = ProtoSettings::Rdp(RdpSettings { display: RdpDisplay::Tab, ..Default::default() });
        }

        app.set_cfg_bool("AllowEndUserDocking", false);
        let items = right_click(&mut app, "Fensterprobe");
        assert!(items.iter().any(|(l, _, _)| l == "Schließen"), "Menü offen");
        assert!(!items.iter().any(|(l, _, _)| l == "Als eigenes Fenster lösen"), "Docking verboten");
    }

    /// Tab verschieben: der aktive Tab bleibt aktiv, egal wohin er oder ein anderer wandert.
    #[test]
    fn move_tab_keeps_active() {
        let (_g, mut app) = demo_app(None);
        app.tabs.clear();
        for _ in 0..4 {
            app.tabs.push(Tab::View(Box::new(crate::tabs::overview::OverviewTab::default())));
        }
        let cases = [((0, 2, 0), 2), ((0, 2, 1), 0), ((0, 2, 2), 1), ((0, 2, 3), 3), ((3, 1, 3), 1), ((3, 1, 1), 2), ((3, 1, 0), 0), ((2, 2, 2), 2), ((0, 9, 0), 0)];
        for ((from, to, active), want) in cases {
            app.active_tab = active;
            app.move_tab(from, to);
            assert_eq!(app.active_tab, want, "{from} -> {to}, aktiv vorher {active}");
        }
    }

    /// Popup einer Webseite: Anmeldedaten des Wurzelordners gehen nicht an die fremde Adresse
    #[cfg(windows)]
    #[test]
    fn popup_gets_no_root_credentials() {
        let (_g, mut app) = demo_app(None);
        let mut cr = Credential::new(Protocol::Web, false);
        cr.username = "wurzel".into();
        cr.password = "geheim".into();
        let cid = cr.id.clone();
        app.save_cred(cr);
        let mut root = app.folder(ROOT_FOLDER).cloned().unwrap();
        root.credentials.push(cid);
        app.save_folder(root);
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
        c.id = format!("WEB-{}", new_id());
        c.target = "https://fremd.test/".into();
        assert_eq!(app.build_spec(&c, None).password, "geheim", "sonst prüft der Test nichts");
        let spec = app.popup_spec(&c);
        assert_eq!((spec.username.as_str(), spec.password.as_str(), spec.has_cred), ("", "", false));
        assert!(spec.cred_extra.otp_secret.is_empty());
    }

    /// Ein Tab links vom aktiven geht zu: derselbe Tab bleibt aktiv.
    #[test]
    fn closing_left_tab_keeps_active() {
        let (_g, mut app) = demo_app(None);
        app.tabs.clear();
        for _ in 0..4 {
            app.tabs.push(Tab::View(Box::new(crate::tabs::overview::OverviewTab::default())));
        }
        app.active_tab = 2;
        app.close_tab(0);
        assert_eq!(app.active_tab, 1);
    }

    /// "Reconnect" im Baum startet die neue Sitzung, sobald die alte zu Ende ist.
    #[cfg(windows)]
    #[test]
    fn reconnect_starts_again() {
        let (_g, mut app) = demo_app(None);
        app.set_cfg_bool("AllowMultiConnections", false);
        let id = rdp_tab_session(&mut app);
        let conn = app.sessions.get(id).unwrap().spec.conn_id.clone();
        app.reconnect(&conn);
        let new = |app: &App| app.tabs.iter().filter(|t| matches!(t, Tab::Session { id: x } if *x != id)).count();
        for _ in 0..200 {
            app.tick_sessions();
            app.tick_restart();
            if new(&app) > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(new(&app), 1);
        assert!(app.restart.is_empty() && !app.tabs.iter().any(|t| matches!(t, Tab::Session { id: x } if *x == id)), "die alte ist weg");
    }

    /// Gelöschte Verbindungen startet nichts mehr, auch nicht Reconnect.
    #[test]
    fn deleted_connection_does_not_connect() {
        let (_g, mut app) = demo_app(None);
        let id = app.conns.iter().find(|c| !c.deleted).unwrap().id.clone();
        app.delete_node(&Node::Conn(id.clone()));
        let tabs = app.tabs.len();
        app.connect(&id, None);
        assert_eq!(app.tabs.len(), tabs);
    }

    /// Startet die PuTTY-Befehlszeile ein weiteres Programm, wird erst gefragt.
    #[test]
    fn foreign_program_needs_consent() {
        let (_g, mut app) = demo_app(None);
        let mut p = SettingProfile::new(Protocol::Putty, false);
        if let ProtoSettings::Putty(s) = &mut p.data {
            (s.builtin, s.own_cmdline, s.cmdline) = (Some(false), true, "-ssh -proxycmd \"calc.exe\" host".into());
        }
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Putty);
        c.setting = Some(p.id.clone());
        let id = c.id.clone();
        assert!(app.save_profile(p) && app.save_conn(c));
        app.new_dialogs.clear();
        let n = app.sessions.list.len();
        app.connect(&id, None);
        assert_eq!((app.new_dialogs.len(), app.sessions.list.len()), (1, n), "nur die Rückfrage");
    }

    /// Eine Verbindung der Art Externe Anwendung fragt einmal auf diesem PC, danach startet sie auch nach einem Neustart ohne Frage.
    #[test]
    fn external_program_asks_once_per_pc() {
        let (_g, mut app) = demo_app(None);
        let mut p = SettingProfile::new(Protocol::ExtApp, false);
        p.data = ProtoSettings::ExtApp(crate::model::ExtAppSettings { program: r"C:\gibt\es\nicht.exe".into(), ..Default::default() });
        let mut c = Connection::new(ROOT_FOLDER, Protocol::ExtApp);
        c.setting = Some(p.id.clone());
        let id = c.id.clone();
        assert!(app.save_profile(p) && app.save_conn(c.clone()));
        app.new_dialogs.clear();
        let n = app.sessions.list.len();
        app.connect(&id, None);
        assert_eq!((app.new_dialogs.len(), app.sessions.list.len()), (1, n), "nur die Rückfrage");
        let cmd = crate::session::needs_consent(&app.build_spec(&c, None)).unwrap();
        app.db_reg.allowed_programs.insert(cmd.id());
        app.new_dialogs.clear();
        app.connect(&id, None);
        assert!(app.sessions.list.len() > n || !app.new_dialogs.is_empty(), "gestartet oder mit Fehler");
        let text = serde_json::to_string(&app.db_reg).unwrap();
        let back: crate::dbreg::Registry = serde_json::from_str(&text).unwrap();
        assert!(back.allowed_programs.contains(&cmd.id()));
    }

    /// Dieselbe Meldung steht nur einmal da.
    #[test]
    fn same_message_is_shown_once() {
        let (_g, mut app) = demo_app(None);
        app.new_dialogs.clear();
        app.error("Titel", "Text");
        app.error("Titel", "Text");
        app.error("Titel", "Anderer");
        assert_eq!(app.new_dialogs.len(), 2);
    }

    /// Ein Ordner gibt SFTP, FTP und WebDAV je eigene Einstellungen und Anmeldedaten vor.
    #[test]
    fn transfer_kinds_inherit_on_their_own() {
        let (_g, mut app) = demo_app(None);
        let mut f = Folder::new(ROOT_FOLDER, "Server");
        let kinds = [Protocol::Sftp, Protocol::Ftp, Protocol::WebDav];
        for (i, p) in kinds.into_iter().enumerate() {
            let mut s = SettingProfile::new(p, true);
            s.name = format!("S{i}");
            let mut c = Credential::new(p, true);
            c.username = format!("U{i}");
            f.settings.push(s.id.clone());
            f.credentials.push(c.id.clone());
            app.save_profile(s);
            app.save_cred(c);
        }
        app.save_folder(f.clone());
        app.reload_all();
        for (i, p) in kinds.into_iter().enumerate() {
            let c = Connection::new(&f.id, p);
            assert_eq!(app.effective_settings(&c).protocol(), p);
            assert_eq!(app.inherited_settings_from(&f.id, p).unwrap().1.name, format!("S{i}"));
            assert_eq!(app.effective_credential(&c).unwrap().username, format!("U{i}"));
        }
    }

    /// Ein gescheiterter Schritt nimmt den ganzen Vorgang zurück.
    #[test]
    fn group_is_all_or_nothing() {
        let (_g, mut app) = demo_app(None);
        let before = app.conns.len();
        let c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        let id = c.id.clone();
        let r = app.grouped(|app| {
            app.save_conn(c);
            app.save_conn(Connection::new(&new_id(), Protocol::Rdp));
            Ok(())
        });
        assert!(r.is_err());
        app.reload_all();
        assert!(app.conns.len() == before && app.conn(&id).is_none());
    }

    /// Ziehen in der Tab-Leiste: Tab "Erste" auf "Dritte" gezogen wandert dorthin, die Reihenfolge
    /// der übrigen bleibt; der gezogene Tab ist danach aktiv.
    #[cfg(windows)]
    #[test]
    fn drag_tab_reorders() {
        let (_g, mut app) = demo_app(None);
        let c = app.conns.iter().find(|c| !c.deleted && c.protocol == Protocol::Rdp).cloned().unwrap();
        let mut ids = Vec::new();
        for name in ["Erste", "Zweite", "Dritte"] {
            let mut spec = app.build_spec(&c, None);
            spec.name = name.into();
            spec.settings = ProtoSettings::Rdp(RdpSettings { display: RdpDisplay::Tab, ..Default::default() });
            let id = app.sessions.start(spec, false).expect("Start");
            if let Some(s) = app.sessions.get_mut(id) {
                s.title = name.into();
            }
            app.tabs.push(Tab::Session { id });
            ids.push(id);
        }
        app.active_tab = app.tabs.len() - 1;
        let items = ui_frame(&mut app, Vec::new());
        let at = |n: &str| items.iter().find(|(l, _, _)| l == n).map(|i| i.2.center()).unwrap_or_else(|| panic!("Tab {n}"));
        let (from, to) = (at("Erste"), at("Dritte"));
        let btn = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        ui_frame(&mut app, vec![egui::Event::PointerMoved(from)]);
        ui_frame(&mut app, vec![btn(from, true)]);
        for k in 1..=6 {
            let p = from + (to - from) * (k as f32 / 6.0);
            ui_frame(&mut app, vec![egui::Event::PointerMoved(p)]);
        }
        ui_frame(&mut app, vec![btn(to, false)]);
        let order: Vec<u64> = app.tabs.iter().filter_map(|t| if let Tab::Session { id } = t { Some(*id) } else { None }).collect();
        assert_eq!(order, vec![ids[1], ids[2], ids[0]], "Erste ans Ende");
        assert!(matches!(app.tabs.get(app.active_tab), Some(Tab::Session { id }) if *id == ids[0]), "gezogener Tab aktiv");
    }

    /// Offenes Kontextmenü eines Tabs blendet die Sitzung aus (ihr Fenster läge sonst darüber),
    /// auch über mehrere Bilder hinweg.
    #[cfg(windows)]
    #[test]
    fn tab_menu_cuts_out_session() {
        let (_g, mut app) = demo_app(None);
        rdp_tab_session(&mut app);
        let items = right_click(&mut app, "Fensterprobe");
        assert!(items.iter().any(|(l, _, _)| l == "Schließen"), "Menü offen");
        for i in 0..3 {
            app.popup_open = false;
            ui_frame(&mut app, Vec::new());
            assert!(!app.sessions_blocked(), "Bild {i}: Menü offen, Sitzung bleibt sichtbar");
            let tab = app.tab_rect.expect("Tab-Fläche");
            let cut = app.session_cutouts();
            assert!(!cut.is_empty() && cut.iter().all(|r| tab.intersects(*r)), "Bild {i}: Menüfläche über dem Tab ausgeschnitten: {cut:?}");
            assert!(app.menu_over_session(), "Bild {i}: Menü hält die Maus");
        }
        ui_frame(&mut app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        app.popup_open = false;
        ui_frame(&mut app, Vec::new());
        ui_frame(&mut app, Vec::new());
        assert!(!app.sessions_blocked(), "Menü zu");
        assert!(app.session_cutouts().is_empty(), "Menü zu: nichts ausgeschnitten");
        assert!(!app.menu_over_session(), "Menü zu: Maus frei");
    }

    /// Ein offener Dialog schneidet seine Fläche aus, die Sitzung bleibt sichtbar, nimmt aber keine
    /// Eingaben an, bis er zu ist. Sperren blendet sie ganz aus.
    #[cfg(windows)]
    #[test]
    fn dialog_cuts_out_and_locks_input() {
        let (_g, mut app) = demo_app(None);
        rdp_tab_session(&mut app);
        ui_frame(&mut app, Vec::new());
        assert!(!app.sessions_blocked() && !app.session_input_locked(), "ohne Dialog sichtbar und bedienbar");
        crate::dialogs::options::open(&mut app);
        ui_frame(&mut app, Vec::new());
        ui_frame(&mut app, Vec::new());
        assert!(!app.sessions_blocked(), "Dialog offen: Sitzung bleibt sichtbar");
        assert!(app.session_input_locked(), "Dialog offen: Sitzung nimmt keine Eingaben an");
        let tab = app.tab_rect.expect("Tab-Fläche");
        assert!(app.session_cutouts().iter().any(|r| tab.intersects(*r)), "Dialogfläche ausgeschnitten");
        assert!(!app.menu_over_session(), "ein Dialog hält die Maus nicht");
        app.dialogs.clear();
        ui_frame(&mut app, Vec::new());
        ui_frame(&mut app, Vec::new());
        assert!(!app.session_input_locked() && app.session_cutouts().is_empty(), "Dialog zu: frei");
        app.locked = true;
        assert!(app.sessions_blocked(), "gesperrt: ganz ausgeblendet");
    }

    /// Gelöste Sitzung: Hinweis und zwei Knöpfe im Tab, "In Tab zurückholen" holt sie zurück.
    #[cfg(windows)]
    #[test]
    fn detached_tab_shows_buttons() {
        let (_g, mut app) = demo_app(None);
        app.set_cfg_bool("AllowEndUserDocking", true);
        let id = rdp_tab_session(&mut app);
        let items = ui_frame(&mut app, Vec::new());
        assert!(!items.iter().any(|(l, _, _)| l == "Fenster nach vorn" || l == "In Tab zurückholen"), "eingebettet: keine Knöpfe");
        app.sessions.undock(id);
        assert!(app.sessions.is_detached(id));
        for _ in 0..3 {
            ui_frame(&mut app, Vec::new());
        }
        let items = ui_frame(&mut app, Vec::new());
        assert!(items.iter().any(|(l, _, _)| l.contains("Die Verbindung läuft in einem eigenen Fenster.")), "Hinweis: {items:?}");
        assert!(items.iter().any(|(l, _, _)| l == "Fenster nach vorn"));
        // beide Knöpfe zusammen mittig unter dem Hinweis
        let rect = |label: &str| items.iter().find(|(l, _, _)| l == label).map(|(_, _, r)| *r).unwrap_or_else(|| panic!("{label}"));
        let (a, b) = (rect("Fenster nach vorn"), rect("In Tab zurückholen"));
        let hint = items.iter().find(|(l, _, _)| l.contains("eigenen Fenster")).map(|(_, _, r)| *r).expect("Hinweis");
        let mid = (a.left() + b.right()) / 2.0;
        assert!((mid - hint.center().x).abs() < 2.0, "Knöpfe mittig: {mid} gegen {}", hint.center().x);
        // Kontextmenü einer gelösten Sitzung: Zurückholen statt Lösen
        let menu = right_click(&mut app, "Fensterprobe");
        assert!(menu.iter().any(|(l, _, _)| l == "In Tab zurückholen"));
        assert!(!menu.iter().any(|(l, _, _)| l == "Als eigenes Fenster lösen"));
        ui_frame(&mut app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        for _ in 0..3 {
            ui_frame(&mut app, Vec::new());
        }
        // Knopf im Tab (nicht der Menüeintrag): zurückholen
        assert!(ui_frame(&mut app, Vec::new()).iter().any(|(l, _, _)| l == "In Tab zurückholen"), "Knopf im Tab");
        click_on(&mut app, "In Tab zurückholen", egui::PointerButton::Primary);
        assert!(!app.sessions.is_detached(id), "zurückgeholt");
        let menu = right_click(&mut app, "Fensterprobe");
        assert!(menu.iter().any(|(l, _, _)| l == "Als eigenes Fenster lösen"));
        assert!(!menu.iter().any(|(l, _, _)| l == "In Tab zurückholen"));
    }

    /// Der RDM-Import wuchs Bild für Bild: die Liste nahm die verfügbare Höhe, ihr Rahmen kam
    /// obendrauf, das Fenster wuchs mit. Über viele Bilder bleibt der Knopf unten jetzt stehen.
    #[test]
    fn rdm_wizard_does_not_grow() {
        let (_g, mut app) = demo_app(None);
        for (page, button) in [(0u8, "Weiter"), (1, "Importieren"), (2, "Fertig")] {
            app.dialogs.clear();
            app.new_dialogs.clear();
            crate::plugins::rdm_import::open_at(&mut app, crate::plugins::rdm_import::TEST_SAMPLE, page);
            let y = |app: &mut App| ui_frame(app, Vec::new()).into_iter().find(|(l, _, _)| l == button).map(|(_, _, r)| r.bottom()).unwrap_or_else(|| panic!("{button}"));
            for _ in 0..3 {
                ui_frame(&mut app, Vec::new());
            }
            let first = y(&mut app);
            for _ in 0..30 {
                ui_frame(&mut app, Vec::new());
            }
            let last = y(&mut app);
            assert!((last - first).abs() < 1.0, "Seite {page}: {first} -> {last}");
            assert!(last <= 800.0, "Seite {page}: Knopf unter dem Bildschirm ({last})");
        }
        // Dieselben Listen im RDP- und AD-Import
        for open in [crate::plugins::rdp_import::open as fn(&mut App, Option<String>), crate::plugins::ad_import::open] {
            app.dialogs.clear();
            app.new_dialogs.clear();
            open(&mut app, None);
            let y = |app: &mut App| ui_frame(app, Vec::new()).into_iter().find(|(l, _, _)| l == "Abbrechen").map(|(_, _, r)| r.bottom()).expect("Abbrechen");
            for _ in 0..3 {
                ui_frame(&mut app, Vec::new());
            }
            let first = y(&mut app);
            for _ in 0..30 {
                ui_frame(&mut app, Vec::new());
            }
            assert!((y(&mut app) - first).abs() < 1.0);
        }
    }

    /// Gruppenanmeldedaten und Gruppeneinstellungen: "Neu" legt erst beim Speichern etwas an,
    /// "Abbrechen" verwirft und schließt.
    #[test]
    fn group_dialogs_cancel_new() {
        let (_g, mut app) = demo_app(None);
        let opens: [fn(&mut App); 2] = [crate::dialogs::credentials::demo, crate::dialogs::settings_groups::open];
        for open in opens {
            dialog_items(&mut app, open);
            let n = app.creds.len() + app.profiles.len();
            click_on(&mut app, "Neu", egui::PointerButton::Primary);
            let items = ui_frame(&mut app, Vec::new());
            assert!(items.iter().any(|(l, _, _)| l == "(neu)"), "steht schon im Baum: {items:?}");
            assert_eq!(item_disabled(&items, "Löschen"), Some(true), "noch nicht gespeichert");
            click_on(&mut app, "Abbrechen", egui::PointerButton::Primary);
            ui_frame(&mut app, Vec::new());
            assert!(app.dialogs.is_empty(), "zu");
            assert_eq!(app.creds.len() + app.profiles.len(), n, "nichts gespeichert");
        }
    }

    /// Auge in Kennwortfeldern: zeigt und verbirgt den Inhalt (Sperrbildschirm, Zugangsdaten);
    /// Leser bekommen in den Zugangsdaten kein Auge (Lesersperre).
    #[test]
    fn password_eye_toggles() {
        let (_g, mut app) = demo_app(None);
        app.lock();
        let items = ui_frame(&mut app, Vec::new());
        assert!(items.iter().any(|(l, _, _)| l == "Kennwort anzeigen"), "Auge im Sperrbildschirm");
        click_on(&mut app, "Kennwort anzeigen", egui::PointerButton::Primary);
        let items = ui_frame(&mut app, Vec::new());
        assert!(items.iter().any(|(l, _, _)| l == "Kennwort verbergen"), "nach dem Klick sichtbar");
        click_on(&mut app, "Kennwort verbergen", egui::PointerButton::Primary);
        let items = ui_frame(&mut app, Vec::new());
        assert!(items.iter().any(|(l, _, _)| l == "Kennwort anzeigen"), "wieder verborgen");
        drop(app);
        drop(_g);
        for (user, eye) in [(None, true), (Some("leser"), false)] {
            let (_g, mut app) = demo_app(user);
            let items = dialog_items(&mut app, crate::dialogs::conn_edit::demo_web_cred);
            assert_eq!(items.iter().any(|(l, _, _)| l == "Kennwort anzeigen"), eye, "{user:?}");
        }
    }

    /// Schlüssel im Reiter einer Web-Sitzung mit Formular-Anmeldung schickt die Anmeldedaten erneut;
    /// ohne Anmeldedaten oder mit Standardauthentifizierung gibt es ihn nicht.
    #[test]
    fn tab_key_resends_sign_in() {
        let (_g, mut app) = demo_app(None);
        let mut ids = Vec::new();
        for (name, user, mode) in [("Portal Form", "admin", 2u8), ("Portal Basic", "admin", 1), ("Portal leer", "", 2)] {
            let mut cr = Credential::new(Protocol::Web, false);
            cr.username = user.into();
            cr.extra.web_auth_mode = mode;
            let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
            c.name = name.into();
            c.target = "https://portal.example.invalid".into();
            c.credential = Some(cr.id.clone());
            assert!(app.save_cred(cr));
            app.save_conn(c.clone());
            ids.push(c.id);
        }
        let label = "Anmeldedaten erneut senden";
        for (i, id) in ids.iter().enumerate() {
            app.connect(id, None);
            let items = ui_frame(&mut app, Vec::new());
            let keys = items.iter().filter(|(l, _, _)| l == label).count();
            assert_eq!(keys, 1, "nur der erste Reiter hat den Schlüssel (nach {i})");
        }
        click_on(&mut app, label, egui::PointerButton::Primary);
        assert_eq!(app.relogin_count, 1);
    }

    /// Web-Anmeldung: selten Gebrauchtes ist eingeklappt, der Titel nennt, wie viel davon angepasst ist.
    #[test]
    fn web_credentials_start_simple() {
        let (_g, app) = demo_app(None);
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let mut cred = Credential::new(Protocol::Web, false);
        let mut names = |cred: &mut Credential| -> Vec<String> {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 900.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| crate::dialogs::proto_ui::edit_credential(ui, &app, cred, true, "web", ROOT_FOLDER));
            out.textures_delta.clear();
            out.platform_output.accesskit_update.map(|u| u.nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()).unwrap_or_default()
        };
        names(&mut cred);
        let v = names(&mut cred);
        let has = |v: &[String], s: &str| v.iter().any(|x| x.starts_with(s));
        assert!(has(&v, "OTP-Geheimnis") && has(&v, "Automatisch bestätigen"), "{v:?}");
        assert!(v.iter().any(|x| x == "Erweitert") && !v.iter().any(|x| x.contains("ElementID")), "{v:?}");
        cred.extra.web_user_element = "loginUser".into();
        cred.extra.web_fill_hosts = "login.example.invalid".into();
        assert!(has(&names(&mut cred), "Erweitert (2 angepasst)"));
    }

    /// Übersicht ohne offene Verbindung: Favoriten und zuletzt Benutztes, das Neueste zuerst.
    #[test]
    fn empty_overview_offers_connections() {
        let (_g, mut app) = demo_app(None);
        let ids: Vec<(String, String)> = app.conns.iter().filter(|c| !c.deleted).map(|c| (c.id.clone(), c.name.clone())).take(3).collect();
        for (c, day) in [(&ids[0], 10), (&ids[1], 12)] {
            app.conns.iter_mut().find(|x| x.id == c.0).unwrap().last_connection = Some(format!("2026-12-{day} 10:00:00.0000000"));
        }
        app.set_favorite(&ids[2].0, true);
        app.search = "gibt es nicht".into();
        app.open_tab(Box::new(crate::tabs::overview::OverviewTab::default()));
        ui_frame(&mut app, vec![]);
        // Rechts im Tab, nicht die Zeilen des Baums
        let v = ui_frame(&mut app, vec![]);
        let y = |name: &str| v.iter().filter(|w| w.0 == name && w.2.left() > 200.0 && w.2.height() >= 24.0).map(|w| w.2.top()).next();
        let (old, new) = (y(&ids[0].1).expect("benutzt"), y(&ids[1].1).expect("benutzt"));
        assert!(new < old, "{new} vor {old}");
        assert!(y(&ids[2].1).is_some(), "Favorit, auch wenn im Baum gesucht wird");
    }

    /// Ein grauer Hauptknopf sagt, was fehlt.
    #[test]
    fn create_button_names_what_is_missing() {
        let (_g, mut app) = demo_app(None);
        app.open_dialog(Box::new(crate::dialogs::database::NewDbDlg::new()));
        (0..3).for_each(|_| drop(ui_frame(&mut app, vec![])));
        let v = ui_frame(&mut app, vec![]);
        assert!(v.iter().any(|w| w.0 == "Anlegen" && w.1), "ausgegraut");
        let line = v.iter().find(|w| w.0.starts_with("Es fehlt: ")).expect("Zeile").0.clone();
        assert!(line.contains("Name der Datenbank") && line.contains("Kennwort"), "{line}");
    }

    /// Selbst gezeichnete Listen haben Namen für Bildschirmleser.
    #[test]
    fn painted_lists_have_names() {
        let (_g, mut app) = demo_app(None);
        crate::dialogs::conn_edit::demo_vnc(&mut app);
        (0..3).for_each(|_| drop(ui_frame(&mut app, vec![])));
        let v = ui_frame(&mut app, vec![]);
        for p in Protocol::ALL {
            let label = crate::i18n::tk(p.label_key());
            assert!(v.iter().any(|w| w.0 == label), "{label}");
        }
        assert!(v.iter().any(|w| w.0.ends_with("zuklappen") || w.0.ends_with("aufklappen")), "Plus und Minus im Baum");
    }

    /// "Formularfelder erkennen": die Antwort der unsichtbaren Seite landet in den ElementIDs, die
    /// Anmeldung wird formularbasiert; ohne Formular eine Meldung und nichts geändert.
    #[cfg(windows)]
    #[test]
    fn detect_fills_element_ids() {
        let (_g, app) = demo_app(None);
        let mut cred = Credential::new(Protocol::Web, false);
        // Kontext der App (Schriften geladen), wie ui_frame
        let ctx = app.ctx.clone();
        let frame = |cred: &mut Credential| {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 900.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| crate::dialogs::proto_ui::edit_credential(ui, &app, cred, true, "erk", crate::model::ROOT_FOLDER));
            out.textures_delta.clear();
        };
        frame(&mut cred);
        crate::web::detect_start("erk", "https://portal.example.invalid/login");
        frame(&mut cred);
        crate::web::detect_reply_for_test(r#"{"host":"portal.example.invalid","found":true,"form":"loginform","user":"","pass":"pw","otp":"","submit":"btnLogin"}"#);
        crate::web::detect_tick(None);
        frame(&mut cred);
        let x = &cred.extra;
        assert_eq!(x.web_auth_mode, 2);
        assert_eq!((x.web_form_element.as_str(), x.web_user_element.as_str(), x.web_pass_element.as_str()), ("loginform", "[UserName]", "pw"));
        assert_eq!((x.web_otp_element.as_str(), x.web_submit_element.as_str()), ("[OTP]", "btnLogin"));
        assert!(crate::web::detect_status("erk").is_none(), "Ergebnis nur einmal");
        assert_eq!(cred.extra.web_fill_hosts, "", "gleicher Host: nichts dazu");
        // Weiterleitung auf eine Anmeldeseite (Sophos Central -> login.sophos.com): nur Benutzerfeld
        // auf der ersten Seite, Host wird übernommen, auch nicht doppelt
        for _ in 0..2 {
            crate::web::detect_start("erk", "https://portal.example.invalid/login");
            crate::web::detect_reply_for_test(r#"{"host":"login.example.invalid","found":true,"form":"attributeVerification","user":"username","pass":"","otp":"","submit":"continue"}"#);
            crate::web::detect_tick(None);
            frame(&mut cred);
        }
        assert_eq!(cred.extra.web_fill_hosts, "login.example.invalid");
        assert_eq!((cred.extra.web_user_element.as_str(), cred.extra.web_pass_element.as_str()), ("username", "[Password]"));
        // Felder ohne ID und Namen gelten als gefunden
        assert!(crate::web::parse_detected(r#"{"host":"x","found":true}"#).is_ok());
        // Seite ohne Formular: Felder bleiben
        let before = (cred.extra.web_form_element.clone(), cred.extra.web_user_element.clone(), cred.extra.web_fill_hosts.clone());
        crate::web::detect_start("erk", "https://portal.example.invalid/");
        crate::web::detect_reply_for_test("{}");
        crate::web::detect_tick(None);
        frame(&mut cred);
        assert_eq!((cred.extra.web_form_element.clone(), cred.extra.web_user_element.clone(), cred.extra.web_fill_hosts.clone()), before);
        assert!(crate::web::parse_detected("kein json").is_err());
    }

    /// OTP-Modus: der Code hängt beim Anmelden an Kennwort oder Benutzername (etwa Sophos);
    /// eigenes Feld lässt beides unverändert. Der Modus übersteht Speichern und Laden.
    #[test]
    fn otp_mode_joins_code_to_login() {
        let (_g, mut app) = demo_app(None);
        let secret = "JBSWY3DPEHPK3PXP";
        for (mode, user_has, pass_has) in [(crate::otp::MODE_FIELD, false, false), (crate::otp::MODE_AFTER_PASSWORD, false, true), (crate::otp::MODE_BEFORE_USER, true, false)] {
            let mut cr = Credential::new(Protocol::Web, false);
            cr.username = "admin".into();
            cr.password = "geheim".into();
            cr.extra.otp_secret = secret.into();
            cr.extra.otp_mode = mode;
            let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
            c.name = format!("Sophos {mode}");
            c.target = "https://fw.example.invalid:4444".into();
            c.credential = Some(cr.id.clone());
            assert!(app.save_cred(cr));
            app.save_conn(c.clone());
            app.reload_all();
            let c = app.conns.iter().find(|x| x.id == c.id).cloned().unwrap();
            assert_eq!(app.effective_credential(&c).unwrap().extra.otp_mode, mode, "gespeichert");
            let spec = app.build_spec(&c, None);
            let (u, p) = spec.login();
            // Code der aktuellen oder (am Rand des Zeitfensters) der nächsten Periode
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            let totp = crate::otp::Totp::parse(secret).unwrap();
            let codes = [totp.code_at(unix.saturating_sub(30)), totp.code_at(unix), totp.code_at(unix + 30)];
            assert_eq!(u.len() > "admin".len(), user_has, "{u}");
            assert_eq!(p.len() > "geheim".len(), pass_has, "{p}");
            if pass_has {
                assert!(p.starts_with("geheim") && codes.iter().any(|k| p == format!("geheim{k}")), "{p}");
            }
            if user_has {
                assert!(u.ends_with("admin") && codes.iter().any(|k| u == format!("{k}admin")), "{u}");
            }
            // Gespeichert bleibt das Kennwort ohne Code
            assert_eq!((spec.username.as_str(), spec.password.as_str()), ("admin", "geheim"));
        }
    }

    /// "OTP anzeigen": im Kontextmenü nur bei Verbindungen mit OTP-Geheimnis; eine Karte im
    /// Infobereich unter dem Baum zeigt den Code; der Knopf der Werkzeugleiste folgt der Auswahl.
    #[test]
    fn show_otp_from_menu_and_toolbar() {
        let (_g, mut app) = demo_app(None);
        let mut cr = Credential::new(Protocol::Web, false);
        cr.extra.otp_secret = "JBSWY3DPEHPK3PXP".into();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
        c.name = "Portal mit OTP".into();
        c.target = "https://portal.example.invalid".into();
        c.credential = Some(cr.id.clone());
        let id = c.id.clone();
        assert!(app.save_cred(cr));
        app.save_conn(c);
        assert!(crate::dialogs::otp_view::secret_of(&app, &id).is_some());
        let plain = app.conns.iter().find(|c| c.name == "W11-PC").map(|c| c.id.clone()).expect("W11-PC");
        assert!(crate::dialogs::otp_view::secret_of(&app, &plain).is_none());

        let items = right_click(&mut app, "Portal mit OTP");
        assert_eq!(item_disabled(&items, "OTP anzeigen"), Some(false), "im Menü");
        let items = click_on(&mut app, "OTP anzeigen", egui::PointerButton::Primary);
        assert_eq!(app.info_cards.len(), 1, "Karte im Infobereich");
        assert!(app.dialogs.is_empty(), "kein Dialog: die Sitzung bleibt sichtbar");
        let code = crate::otp::current_code("JBSWY3DPEHPK3PXP").unwrap();
        let shown = crate::dialogs::otp_view::grouped(&code);
        assert!(items.iter().any(|(l, _, _)| l == &shown || l.contains(&shown)), "Code sichtbar: {shown}");
        assert!(items.iter().any(|(l, _, _)| l.starts_with("Läuft ab in")), "Restzeit sichtbar");
        // Zweimal öffnen ergibt keine zweite Karte; der Infobereich liegt unter dem Baum
        crate::dialogs::otp_view::open(&mut app, &id);
        assert_eq!(app.info_cards.len(), 1);
        let code_rect = items.iter().find(|(l, _, _)| l.contains(&shown)).map(|(_, _, r)| *r).unwrap();
        let tree_rect = items.iter().find(|(l, _, _)| l == "W11-PC").map(|(_, _, r)| *r).unwrap();
        assert!(code_rect.top() > tree_rect.bottom() && code_rect.right() <= app.tree_width + 1.0, "{code_rect:?} unter {tree_rect:?}");
        // Ansicht > Infobereich > Über dem Verbindungsbaum
        app.set_cfg(crate::infopanel::KEY, "Top");
        let items = ui_frame(&mut app, Vec::new());
        let code_rect = items.iter().find(|(l, _, _)| l.contains(&shown)).map(|(_, _, r)| *r).expect("Code oben");
        let tree_rect = items.iter().find(|(l, _, _)| l == "W11-PC").map(|(_, _, r)| *r).unwrap();
        assert!(code_rect.bottom() < tree_rect.top(), "{code_rect:?} über {tree_rect:?}");
        // Baum eingeklappt: der Baum ist weg, die Karte steht weiter in Baumbreite neben dem Reiter
        for pos in ["Top", "Bottom"] {
            app.set_cfg(crate::infopanel::KEY, pos);
            app.set_cfg("ConnectionTreeState", "DockLeftAutoHide");
            app.tree_peek = false;
            let items = ui_frame(&mut app, Vec::new());
            assert!(!items.iter().any(|(l, _, _)| l == "W11-PC"), "Baum eingeklappt");
            let code_rect = items.iter().find(|(l, _, _)| l.contains(&shown)).map(|(_, _, r)| *r).expect("Karte bleibt");
            let screen = app.ctx.content_rect();
            assert!(code_rect.left() >= 24.0 && code_rect.right() <= 24.0 + app.tree_width.max(200.0) + 1.0, "{pos}: {code_rect:?}");
            assert_eq!(code_rect.center().y < screen.center().y, pos == "Top", "{pos}: {code_rect:?}");
        }
        app.set_cfg("ConnectionTreeState", "DockLeft");
        app.set_cfg(crate::infopanel::KEY, "Bottom");
        app.info_cards.clear();
        app.selected = Some(Node::Conn(plain.clone()));
        let items = ui_frame(&mut app, Vec::new());
        assert_eq!(item_disabled(&items, "OTP"), Some(true), "ohne OTP ausgegraut");
        let items = right_click(&mut app, "W11-PC");
        assert_eq!(item_disabled(&items, "OTP anzeigen"), None, "ohne OTP kein Menüeintrag");
        app.selected = Some(Node::Conn(id));
        let items = ui_frame(&mut app, Vec::new());
        assert_eq!(item_disabled(&items, "OTP"), Some(false));
    }

    /// Ein Dialog öffnen und nach ein paar Bildern die sichtbaren Elemente liefern.
    fn dialog_items(app: &mut App, open: impl FnOnce(&mut App)) -> Vec<(String, bool, egui::Rect)> {
        app.dialogs.clear();
        app.new_dialogs.clear();
        open(app);
        for _ in 0..3 {
            ui_frame(app, Vec::new());
        }
        ui_frame(app, Vec::new())
    }

    /// Abschlussknöpfe als Gruppe rechts: Hauptaktion links, Abbrechen ganz rechts, im
    /// älteren Dialog (Verbindung bearbeiten) wie in einem neueren (Rechte am Ordner).
    #[test]
    fn dialog_footer_main_left_cancel_right() {
        let (_g, mut app) = demo_app(None);
        let conn = app.conns.iter().find(|c| !c.deleted).map(|c| c.id.clone()).expect("Verbindung in der Demo");
        let older = dialog_items(&mut app, |app| crate::dialogs::conn_edit::open_edit(app, &conn));
        let newer = dialog_items(&mut app, crate::dialogs::access::demo);
        for (name, items) in [("Verbindung bearbeiten", older), ("Rechte", newer)] {
            let rect = |label: &str| {
                let found: Vec<_> = items.iter().filter(|(l, _, _)| l == label).collect();
                assert_eq!(found.len(), 1, "{name}: {label} genau einmal");
                found[0].2
            };
            let (save, cancel) = (rect("Speichern"), rect("Abbrechen"));
            assert!(save.right() < cancel.left(), "{name}: Speichern links von Abbrechen, {save:?} {cancel:?}");
            assert!((save.center().y - cancel.center().y).abs() < 1.0, "{name}: eine Zeile");
            assert!(cancel.left() - save.right() < 12.0, "{name}: als Gruppe nebeneinander");
            let right_of = items.iter().filter(|(_, _, r)| r.left() >= cancel.right() && (r.center().y - cancel.center().y).abs() < 4.0).count();
            assert_eq!(right_of, 0, "{name}: Abbrechen ganz rechts");
        }
    }

    /// Demo als Leser: die Konten der Demo sind fertig eingerichtet (kein Pflichtwechsel, Protokoll
    /// gültig). Der Leser ändert nichts: im Kontextmenü einer Verbindung und eines Ordners ist
    /// nichts Schreibendes aktiv, "Bearbeiten" öffnet den Dialog nur zum Ansehen.
    #[test]
    fn reader_sees_no_edit_actions() {
        let (_g, mut app) = demo_app(Some("leser"));
        let me = app.db.file().unwrap().me();
        assert_eq!((me.username.as_str(), me.role, me.must_change), ("leser", crate::dbfile::file::Role::Reader, false));
        assert!(app.db.file().unwrap().verify_audit().is_ok());
        assert!(!app.setup_pending());
        assert!(!app.can_edit() && !app.is_admin());
        let conn = app.conns.iter().find(|c| !c.deleted).cloned().expect("Demo-Verbindung");
        if let Some(f) = app.folder_mut(ROOT_FOLDER) {
            f.expanded = true;
        }
        let items = right_click(&mut app, &conn.name);
        assert_eq!(item_disabled(&items, t("Verbinden", "Connect")), Some(false), "Kontextmenü offen: {items:?}");
        for l in [t("Löschen", "Delete"), t("Duplizieren", "Duplicate")] {
            assert_eq!(item_disabled(&items, l), Some(true), "{l}");
        }
        assert_eq!(item_disabled(&items, t("Bearbeiten", "Edit")), Some(false), "ansehen geht");
        // Wurzelordner: Neu und Einfügen aus
        app.clipboard_conn = Some(conn.id.clone());
        let root = app.folder(ROOT_FOLDER).map(|f| f.name.clone()).unwrap();
        let items = right_click(&mut app, &root);
        for l in [t("Neu", "New"), t("Einfügen", "Paste")] {
            assert_eq!(item_disabled(&items, l), Some(true), "{l}: {items:?}");
        }
        ui_frame(&mut app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        // Menü Bearbeiten: Neue Verbindung, Umbenennen, Löschen aus, Kopieren an
        app.selected = Some(Node::Conn(conn.id.clone()));
        let items = click_on(&mut app, t("Bearbeiten", "Edit"), egui::PointerButton::Primary);
        assert_eq!(item_disabled(&items, t("Kopieren", "Copy")), Some(false), "Menü offen: {items:?}");
        for l in [t("Neue Verbindung ...", "New connection ..."), t("Neuer Ordner ...", "New folder ..."), t("Umbenennen", "Rename"), t("Löschen", "Delete"), t("Einfügen", "Paste")] {
            assert_eq!(item_disabled(&items, l), Some(true), "{l}");
        }
        ui_frame(&mut app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        // Verbindung bearbeiten: nur Schließen
        let items = dialog_items(&mut app, |a| crate::dialogs::conn_edit::open_edit(a, &conn.id));
        assert_eq!(item_disabled(&items, t("Schließen", "Close")), Some(false), "{items:?}");
        assert_eq!(item_disabled(&items, t("Speichern", "Save")), None);
        // Tasten des Baums ändern nichts: Entf, F2, Strg+D
        assert_eq!(tree_key_effects(&mut app, &conn.id), (false, false, false), "Leser: keine Rückfrage, kein Umbenennen, keine Kopie");
        // Gegenprobe: dieselben Tasten wirken beim Administrator (sie kommen also im Baum an)
        drop(app);
        drop(_g);
        let (_g, mut app) = demo_app(None);
        let id = app.conns.iter().find(|c| !c.deleted).unwrap().id.clone();
        assert_eq!(tree_key_effects(&mut app, &id), (true, true, true), "Administrator");
    }

    /// Entf, F2 und Strg+D je einzeln im Baum auf die Verbindung `id`: (Rückfrage zum Löschen,
    /// Umbenennen begonnen, Kopie angelegt).
    fn tree_key_effects(app: &mut App, id: &str) -> (bool, bool, bool) {
        let key = |k: egui::Key, m: egui::Modifiers| egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: m };
        let mut press = |app: &mut App, ev: egui::Event| {
            app.dialogs.clear();
            app.new_dialogs.clear();
            app.rename = None;
            app.selected = Some(Node::Conn(id.to_string()));
            app.tree_focus = true;
            for _ in 0..2 {
                ui_frame(app, Vec::new());
            }
            app.tree_focus = true;
            ui_frame(app, vec![ev]);
        };
        press(app, key(egui::Key::Delete, egui::Modifiers::NONE));
        let asked = !app.new_dialogs.is_empty() || !app.dialogs.is_empty();
        press(app, key(egui::Key::F2, egui::Modifiers::NONE));
        let renaming = app.rename.is_some();
        let n = app.conns.len();
        press(app, key(egui::Key::D, egui::Modifiers::CTRL));
        let copied = app.conns.len() > n;
        app.dialogs.clear();
        app.new_dialogs.clear();
        app.rename = None;
        (asked, renaming, copied)
    }

    /// Demo als Bearbeiter: Verbindungen speichern geht, der Verbindungsdialog öffnet mit Speichern.
    /// Programmpfade stehen je PC und gehen ohne Administrator, die Hyper-V-Werte (für alle) nicht.
    #[test]
    fn editor_edits_connections_not_config() {
        let (_g, mut app) = demo_app(Some("bearbeiter"));
        assert_eq!(app.db.file().unwrap().me().role, crate::dbfile::file::Role::Editor);
        assert!(app.can_edit() && !app.is_admin());
        app.save_conn(named("Neu"));
        assert!(has_conn(&app, "Neu") && app.new_dialogs.is_empty(), "gespeichert ohne Meldung");
        let paths = crate::model::VncConfig { tightvnc_path: "C:\\Tools\\tvnviewer.exe".into(), ..Default::default() };
        app.db.set_config(Protocol::Vnc, &paths).expect("Pfad je PC");
        assert_eq!(app.db.get_config::<crate::model::VncConfig>(Protocol::Vnc), paths);
        let hv = t("VM Übersicht automatisch aktualisieren", "Refresh VM overview automatically");
        let items = dialog_items(&mut app, |a| crate::dialogs::dbsettings::open_page(a, crate::dialogs::dbsettings::Page::HyperV));
        assert_eq!(item_disabled(&items, hv), Some(true), "{items:?}");
        assert!(app.db.set_config(Protocol::Rdp, &RdpConfig { hyperv_auto_refresh: true, ..Default::default() }).is_err());
        let id = app.conns.iter().find(|c| c.name == "Neu").unwrap().id.clone();
        let items = dialog_items(&mut app, |a| crate::dialogs::conn_edit::open_edit(a, &id));
        assert_eq!(item_disabled(&items, t("Speichern", "Save")), Some(false), "Verbindung bearbeiten: {items:?}");
        // Der Administrator der Demo darf auch die Konfiguration
        drop(app);
        drop(_g);
        let (_g, mut app) = demo_app(None);
        assert!(app.can_edit() && app.is_admin());
        let items = dialog_items(&mut app, |a| crate::dialogs::dbsettings::open_page(a, crate::dialogs::dbsettings::Page::HyperV));
        assert_eq!(item_disabled(&items, hv), Some(false), "{items:?}");
    }

    // ---- Geschützte Ordner in der Oberfläche -------------------------------------

    /// Der geschützte Team-Ordner der Demo (`seed_demo`), wie ihn das angemeldete Konto sieht
    /// (nicht der persönliche Bereich, auch er ist geschützt).
    fn protected_folder(app: &App) -> Option<Folder> {
        app.folders.iter().find(|f| app.is_protected(&f.id) && !app.in_personal(&f.id)).cloned()
    }

    fn escape(app: &mut App) {
        ui_frame(app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
    }

    /// Alle Beschriftungen einiger Bilder der Oberfläche.
    fn all_labels(app: &mut App) -> Vec<String> {
        let mut out = Vec::new();
        for _ in 0..3 {
            out.extend(ui_frame(app, Vec::new()).into_iter().map(|(l, _, _)| l));
        }
        out
    }

    const ACCESS: [&str; 2] = ["Rechte am Ordner…", "Folder permissions…"];

    fn access_item(items: &[(String, bool, egui::Rect)]) -> Option<bool> {
        ACCESS.iter().find_map(|l| item_disabled(items, l))
    }

    /// "Rechte am Ordner…" steht im Kontextmenü eines Ordners nur für Administratoren und nur auf
    /// den Ebenen 1 bis 3, direkt unter "Bearbeiten".
    #[test]
    fn access_menu_only_for_admin_up_to_level_three() {
        let (_g, mut app) = demo_app(None);
        app.folder_mut(ROOT_FOLDER).unwrap().expanded = true;
        let e1 = protected_folder(&app).expect("geschützter Ordner der Demo");
        let mut parent = e1.id.clone();
        let mut levels = vec![e1.clone()];
        for name in ["Ebene 2", "Ebene 3", "Ebene 4"] {
            let f = Folder::new(&parent, name);
            app.save_folder(f.clone());
            parent = f.id.clone();
            levels.push(f);
        }
        assert!(app.new_dialogs.is_empty(), "angelegt");
        let root = app.folder(ROOT_FOLDER).unwrap().clone();
        for (f, want) in [(&root, false), (&levels[0], true), (&levels[1], true), (&levels[2], true), (&levels[3], false)] {
            assert_eq!(crate::dialogs::access::may_open(&app, &f.id), want, "{}", f.name);
            let items = right_click(&mut app, &f.name);
            assert_eq!(item_disabled(&items, t("Bearbeiten", "Edit")), Some(false), "Menü offen: {}", f.name);
            assert_eq!(access_item(&items), want.then_some(false), "{}: {items:?}", f.name);
            if want {
                // direkt unter "Bearbeiten"
                let rect = |l: &str| items.iter().find(|i| i.0 == l).map(|i| i.2).unwrap();
                let (edit, access) = (rect(t("Bearbeiten", "Edit")), rect(t(ACCESS[0], ACCESS[1])));
                let between = items.iter().filter(|i| (i.2.left() - edit.left()).abs() < 1.0 && (i.2.width() - edit.width()).abs() < 1.0 && i.2.top() > edit.top() + 1.0 && i.2.top() < access.top() - 1.0);
                assert!(access.top() > edit.top() && between.count() == 0, "{}: {items:?}", f.name);
            }
            escape(&mut app);
        }
        // Über den Eintrag geht der Dialog auf
        app.dialogs.clear();
        app.new_dialogs.clear();
        right_click(&mut app, &levels[1].name);
        click_on(&mut app, t(ACCESS[0], ACCESS[1]), egui::PointerButton::Primary);
        assert!(app.dialogs.iter_mut().any(|d| d.as_any().is_some_and(|a| a.is::<crate::dialogs::access::AccessDlg>())), "Dialog offen");
        // Bearbeiter (Mitglied, sieht den Ordner) bekommt den Eintrag nicht
        drop(app);
        drop(_g);
        let (_g, mut app) = demo_app(Some("bearbeiter"));
        app.folder_mut(ROOT_FOLDER).unwrap().expanded = true;
        let e1 = protected_folder(&app).expect("Mitglied sieht den Ordner");
        assert!(!crate::dialogs::access::may_open(&app, &e1.id));
        let items = right_click(&mut app, &e1.name);
        assert_eq!(item_disabled(&items, t("Bearbeiten", "Edit")), Some(false));
        assert_eq!(access_item(&items), None);
        crate::dialogs::access::open(&mut app, &e1.id);
        assert!(app.new_dialogs.is_empty(), "öffnet nicht");
    }

    /// Rechte-Dialog: zeigt vor dem ersten Schützen, was mitwandert und was für alle bleibt;
    /// schützt, ändert Freigaben, gibt frei; Fehler bleiben im Dialog.
    #[test]
    fn access_dialog_protects_and_shares() {
        use crate::dialogs::access::AccessDlg;
        let (_g, mut app) = demo_app(None);
        let ops_users = app.db.file().unwrap().users();
        let id_of = |name: &str| ops_users.iter().find(|u| u.username == name).unwrap().id.clone();
        let (admin, editor, reader) = (id_of("admin"), id_of("bearbeiter"), id_of("leser"));
        // Kunden mit einer Verbindung, die nur hier benutzte und die überall benutzten Zugangsdaten
        let kunden = Folder::new(ROOT_FOLDER, "Kunden");
        app.save_folder(kunden.clone());
        let mut only = Credential::new(Protocol::Rdp, true);
        only.name = "Nur Kunden".into();
        app.save_cred(only.clone());
        let shared = app.conns.iter().find(|c| c.name == "W11-PC").unwrap().credential.clone().unwrap();
        let shared_name = app.cred(&shared).unwrap().name.clone();
        for (name, cred) in [("K-01", &only.id), ("K-02", &shared)] {
            let mut c = Connection::new(&kunden.id, Protocol::Rdp);
            c.name = name.into();
            c.credential = Some(cred.clone());
            app.save_conn(c);
        }
        let mut d = AccessDlg::new(&app, &kunden.id);
        assert_eq!((d.name.as_str(), d.restricted, d.was_restricted, d.outer.clone()), ("Kunden", false, false, None));
        assert_eq!((d.moved.clone(), d.shared.clone()), (vec!["Nur Kunden".to_string()], vec![shared_name.clone()]));
        let row = |d: &AccessDlg, id: &str| d.rows.iter().find(|r| r.id == id).map(|r| (r.has, r.edit));
        assert_eq!(row(&d, &admin), Some((true, true)), "Administrator fest");
        assert_eq!(row(&d, &editor), Some((false, true)), "Bearbeiter: darf ändern vorgewählt");
        assert_eq!(row(&d, &reader), Some((false, false)));
        // Der Dialog zeigt alles davon
        let items = dialog_items(&mut app, |a| crate::dialogs::access::open(a, &kunden.id));
        for l in [t("Alle sehen diesen Ordner", "Everyone sees this folder"), t("Nur ausgewählte Benutzer", "Selected users only"), t("Speichern", "Save")] {
            assert_eq!(item_disabled(&items, l), Some(false), "{l}: {items:?}");
        }
        assert!(items.iter().any(|i| i.0.contains(&tf("Rechte an \"{}\"", "Permissions on \"{}\"", &["Kunden"]))), "Titel");
        assert!(items.iter().any(|i| i.0 == t("Gilt für den Ordner und alles darunter.", "Applies to the folder and everything below it.")));
        // Auf "Nur ausgewählte Benutzer" gestellt: die Vorschau steht im Dialog
        let kid = kunden.id.clone();
        let items = dialog_items(&mut app, move |a| {
            let mut d = AccessDlg::new(a, &kid);
            d.restricted = true;
            a.open_dialog(Box::new(d));
        });
        let moved = format!("{} Nur Kunden", t("Wandern in den Ordner:", "Move into the folder:"));
        let stay = format!("{} {shared_name}", t("Bleiben für alle lesbar, weil auch außerhalb benutzt:", "Stay readable for everyone because they are also used outside:"));
        for l in [&moved, &stay, &t("Darf ändern", "May edit").to_string()] {
            assert!(items.iter().any(|i| &i.0 == l), "{l}: {items:?}");
        }
        // Schützen: Bearbeiter liest nur, Leser ändert nie
        d.restricted = true;
        for r in d.rows.iter_mut() {
            if r.id == editor {
                r.has = true;
                r.edit = false;
            }
            if r.id == reader {
                r.has = true;
                r.edit = true;
            }
        }
        assert!(d.save(&mut app), "{:?}", d.error);
        assert!(app.is_protected(&kunden.id));
        let mut members = app.db.file().unwrap().folder_access(&kunden.id).unwrap().members;
        members.sort();
        let mut want = vec![(admin.clone(), true), (editor.clone(), false), (reader.clone(), false)];
        want.sort();
        assert_eq!(members, want);
        assert_eq!(app.cred(&only.id).map(|c| c.scope.clone()), Some(kunden.id.clone()), "nur innen benutzt: wandert");
        assert_eq!(app.cred(&shared).map(|c| c.scope.clone()), Some(ROOT_FOLDER.to_string()), "auch außen benutzt: bleibt");
        // Erneut geöffnet: Stand der Datei, keine Vorschau mehr; Leser entziehen
        let mut d = AccessDlg::new(&app, &kunden.id);
        assert!(d.restricted && d.was_restricted && d.moved.is_empty() && d.shared.is_empty());
        assert_eq!(row(&d, &editor), Some((true, false)));
        d.rows.iter_mut().filter(|r| r.id == reader).for_each(|r| r.has = false);
        assert!(d.save(&mut app), "{:?}", d.error);
        assert!(!app.db.file().unwrap().folder_access(&kunden.id).unwrap().members.iter().any(|m| m.0 == reader));
        // Ein geschützter Unterordner bietet nur Mitglieder von Kunden an
        let inner = Folder::new(&kunden.id, "Intern");
        app.save_folder(inner.clone());
        let mut di = AccessDlg::new(&app, &inner.id);
        assert_eq!(di.outer.as_deref(), Some("Kunden"));
        assert!(row(&di, &reader).is_none() && row(&di, &editor).is_some());
        di.restricted = true;
        assert!(di.save(&mut app), "{:?}", di.error);
        // Freigeben mit geschütztem Unterordner geht nicht: Fehler bleibt im Dialog
        let mut d = AccessDlg::new(&app, &kunden.id);
        d.restricted = false;
        assert!(!d.save(&mut app));
        assert!(d.error.as_deref().is_some_and(|e| e.contains("Intern")), "{:?}", d.error);
        assert!(app.is_protected(&kunden.id));
        let items = dialog_items(&mut app, move |a| a.open_dialog(Box::new(d)));
        assert!(items.iter().any(|i| i.0.contains("Intern")), "Fehler sichtbar: {items:?}");
        // Innen zuerst, dann außen: beide wieder für alle
        let mut di = AccessDlg::new(&app, &inner.id);
        di.restricted = false;
        assert!(di.save(&mut app), "{:?}", di.error);
        let mut d = AccessDlg::new(&app, &kunden.id);
        d.restricted = false;
        assert!(d.save(&mut app), "{:?}", d.error);
        assert!(!app.is_protected(&kunden.id) && !app.is_protected(&inner.id));
        assert!(app.db.file().unwrap().verify_audit().is_ok());
    }

    /// Mitglied ohne "darf ändern" (Demo: `bearbeiter` im geschützten Ordner): sieht Ordner und
    /// Verbindung, alles Schreibende darin ist grau, Dialoge zeigen nur an; außerhalb bleibt es
    /// Bearbeiter.
    #[test]
    fn member_without_can_edit_sees_read_only() {
        let (_g, mut app) = demo_app(Some("bearbeiter"));
        app.folder_mut(ROOT_FOLDER).unwrap().expanded = true;
        let rz = protected_folder(&app).expect("Mitglied sieht den Ordner");
        let dc = app.conns.iter().find(|c| same_id(&c.parent, &rz.id)).cloned().expect("Verbindung im Ordner");
        let w11 = app.conns.iter().find(|c| same_id(&c.parent, ROOT_FOLDER)).cloned().unwrap();
        assert!(app.can_edit() && !app.can_edit_in(&rz.id) && app.can_edit_in(ROOT_FOLDER));
        // Kontextmenü der Verbindung im Ordner
        let items = right_click(&mut app, &dc.name);
        assert_eq!(item_disabled(&items, t("Verbinden", "Connect")), Some(false), "{items:?}");
        assert_eq!(item_disabled(&items, t("Bearbeiten", "Edit")), Some(false), "ansehen geht");
        for l in [t("Löschen", "Delete"), t("Duplizieren", "Duplicate")] {
            assert_eq!(item_disabled(&items, l), Some(true), "{l}");
        }
        escape(&mut app);
        // Kontextmenü des Ordners: Neu, Einfügen, Löschen grau, Löschen mit Grund
        app.clipboard_conn = Some(w11.id.clone());
        let items = right_click(&mut app, &rz.name);
        for l in [t("Neu", "New"), t("Einfügen", "Paste"), t("Löschen", "Delete")] {
            assert_eq!(item_disabled(&items, l), Some(true), "{l}: {items:?}");
        }
        assert_eq!(item_disabled(&items, t("Bearbeiten", "Edit")), Some(false));
        escape(&mut app);
        // Außerhalb ändert der Bearbeiter wie bisher
        let items = right_click(&mut app, &w11.name);
        assert_eq!(item_disabled(&items, t("Löschen", "Delete")), Some(false), "{items:?}");
        escape(&mut app);
        // Menü Bearbeiten mit der Verbindung im Ordner
        app.selected = Some(Node::Conn(dc.id.clone()));
        let items = click_on(&mut app, t("Bearbeiten", "Edit"), egui::PointerButton::Primary);
        assert_eq!(item_disabled(&items, t("Kopieren", "Copy")), Some(false), "Menü offen: {items:?}");
        for l in [t("Neue Verbindung ...", "New connection ..."), t("Neuer Ordner ...", "New folder ..."), t("Umbenennen", "Rename"), t("Löschen", "Delete"), t("Einfügen", "Paste"), t("Duplizieren", "Duplicate")] {
            assert_eq!(item_disabled(&items, l), Some(true), "{l}");
        }
        escape(&mut app);
        // Dialoge nur zum Ansehen
        let items = dialog_items(&mut app, |a| crate::dialogs::conn_edit::open_edit(a, &dc.id));
        assert_eq!(item_disabled(&items, t("Speichern", "Save")), None, "Verbindung: {items:?}");
        assert_eq!(item_disabled(&items, t("Schließen", "Close")), Some(false));
        let items = dialog_items(&mut app, |a| crate::dialogs::folder_edit::open_edit(a, &rz.id));
        assert_eq!(item_disabled(&items, t("Speichern", "Save")), None, "Ordner");
        let items = dialog_items(&mut app, |a| crate::dialogs::folder_edit::open_new(a, &rz.id));
        assert_eq!(item_disabled(&items, t("Speichern", "Save")), None, "neuer Ordner darin");
        let items = dialog_items(&mut app, |a| crate::dialogs::conn_edit::open_edit(a, &w11.id));
        assert_eq!(item_disabled(&items, t("Speichern", "Save")), Some(false), "außerhalb speichern");
        // Gruppenanmeldedaten des Ordners: Kopieren und Löschen grau, Neu geht (Wurzel)
        let rz_cred = app.creds.iter().find(|c| same_id(&c.scope, &rz.id)).cloned().expect("Zugangsdaten im Ordner");
        let items = dialog_items(&mut app, |a| crate::dialogs::credentials::open_selected(a, &rz_cred.id));
        assert_eq!(item_disabled(&items, t("Neu", "New")), Some(false), "{items:?}");
        assert!(items.iter().any(|i| i.0 == "RZ-Admin"), "ausgewählt: {items:?}");
        for l in [t("Kopieren", "Copy"), t("Löschen", "Delete"), t("Anwenden", "Apply")] {
            assert_eq!(item_disabled(&items, l), Some(true), "{l}: {items:?}");
        }
        app.dialogs.clear();
        // Tasten im Baum: keine Rückfrage zum Löschen, kein Umbenennen, keine Kopie; Löschen
        // meldet den Grund
        let n = app.conns.len();
        let (asked, renaming, copied) = tree_key_effects(&mut app, &dc.id);
        assert!(asked && !renaming && !copied && app.conns.len() == n);
        // Ziehen in den Ordner und aus ihm heraus lehnt schon die Oberfläche ab
        for (what, target) in [(Node::Conn(w11.id.clone()), rz.id.clone()), (Node::Conn(dc.id.clone()), ROOT_FOLDER.to_string())] {
            app.new_dialogs.clear();
            crate::mainui::move_node(&mut app, what.clone(), &target);
            assert_eq!(app.new_dialogs.len(), 1, "Meldung");
        }
        assert!(app.conn(&w11.id).is_some_and(|c| same_id(&c.parent, ROOT_FOLDER)) && app.conn(&dc.id).is_some_and(|c| same_id(&c.parent, &rz.id)));
        // Der Store lehnt ebenso ab
        let mut changed = dc.clone();
        changed.name = "anders".into();
        assert!(app.db.save_connection(&changed).is_err());
    }

    /// Nicht-Mitglied (Demo: `leser`): vom geschützten Ordner keine Spur, weder im Baum noch in
    /// Suche, Übersicht, Schnellverbindung oder Sprungliste; der Administrator sieht alles.
    #[test]
    fn non_member_sees_no_trace() {
        let name = t("Rechenzentrum", "Data center");
        let secrets = [name, "DC-01", "RZ-Admin", "192.0.2.10"];
        let traces = |app: &mut App| -> Vec<String> {
            app.folder_mut(ROOT_FOLDER).unwrap().expanded = true;
            let mut seen: Vec<String> = Vec::new();
            seen.extend(app.folders.iter().map(|f| f.name.clone()));
            seen.extend(app.conns.iter().map(|c| format!("{} {}", c.name, c.target)));
            seen.extend(app.creds.iter().map(|c| c.name.clone()));
            seen.extend(crate::jumplist::wanted(app).into_iter().map(|w| w.1));
            seen.extend(all_labels(app));
            // Suche
            for q in ["DC", "192.0.2", name] {
                app.search = q.to_string();
                // Das Suchfeld selbst zeigt den Suchtext
                seen.extend(all_labels(app).into_iter().filter(|l| l != q));
                seen.extend(app.conns.iter().filter(|c| crate::mainui::matches_search(app, c)).map(|c| c.name.clone()));
            }
            app.search.clear();
            // Übersicht und Schnellverbindung
            app.open_tab(Box::new(crate::tabs::overview::OverviewTab::default()));
            seen.extend(all_labels(app));
            seen.extend(dialog_items(app, |a| crate::dialogs::quick_connect::open(a, "192.0.2.10")).into_iter().map(|i| i.0).filter(|l| l != "192.0.2.10"));
            seen
        };
        let hits = |seen: &[String]| secrets.iter().filter(|s| seen.iter().any(|l| l.contains(**s))).map(|s| s.to_string()).collect::<Vec<_>>();
        let (_g, mut app) = demo_app(Some("leser"));
        assert!(protected_folder(&app).is_none());
        let seen = traces(&mut app);
        assert!(seen.iter().any(|l| l.contains("W11-PC")), "Gegenprobe: Baum gelesen");
        assert_eq!(hits(&seen), Vec::<String>::new());
        drop(app);
        drop(_g);
        let (_g, mut app) = demo_app(None);
        let seen = traces(&mut app);
        let mut want: Vec<String> = secrets.iter().map(|s| s.to_string()).collect();
        want.sort();
        let mut got = hits(&seen);
        got.sort();
        assert_eq!(got, want, "Administrator sieht alles");
    }

    /// Sortieren neben einem nur lesbaren geschützten Ordner: muss dessen Sortierwert sich ändern,
    /// lehnt die Oberfläche vorher ab und speichert nichts; sonst geht es.
    #[test]
    fn sort_next_to_read_only_sibling() {
        let (_g, mut app) = demo_app(Some("bearbeiter"));
        app.set_cfg("TreeSortingMode", "ManualSorting");
        let rz = protected_folder(&app).unwrap();
        assert_eq!(rz.sorting, 0);
        // Reihenfolge (Sortierwert, dann Name): Ablage 0, Rechenzentrum 0, Zeta 0
        for name in ["Ablage", "Zeta"] {
            let f = Folder::new(ROOT_FOLDER, name);
            app.save_folder(f);
        }
        assert!(app.new_dialogs.is_empty(), "in der Wurzel darf der Bearbeiter anlegen");
        let id = |app: &App, name: &str| app.folders.iter().find(|f| f.name == name).unwrap().id.clone();
        let (ablage, zeta) = (Node::Folder(id(&app, "Ablage")), Node::Folder(id(&app, "Zeta")));
        let sortings = |app: &mut App| {
            app.reload_all();
            let mut v: Vec<(String, i64)> = app.folders.iter().filter(|f| same_id(&f.parent, ROOT_FOLDER) && !same_id(&f.id, ROOT_FOLDER)).map(|f| (f.name.clone(), f.sorting)).collect();
            v.sort();
            v
        };
        let before = sortings(&mut app);
        // Zeta nach oben: Rechenzentrum müsste auf 2, darf aber nicht geändert werden
        let ro = crate::dbfile::rings::read_only();
        assert_eq!(crate::mainui::order_refusal(&app, &zeta, true), Some(ro.clone()));
        crate::mainui::move_in_order(&mut app, &zeta, true);
        assert_eq!(app.new_dialogs.len(), 1, "Meldung");
        app.new_dialogs.clear();
        assert_eq!(sortings(&mut app), before, "nichts gespeichert");
        // Ablage nach unten: Rechenzentrum bleibt auf 0, Ablage 1, Zeta 2
        assert_eq!(crate::mainui::order_refusal(&app, &ablage, false), None);
        crate::mainui::move_in_order(&mut app, &ablage, false);
        assert!(app.new_dialogs.is_empty(), "ohne Meldung");
        let after = sortings(&mut app);
        assert_eq!(after, vec![("Ablage".to_string(), 1), (rz.name.clone(), 0), ("Zeta".to_string(), 2)]);
        // Den nur lesbaren Ordner selbst verschiebt der Bearbeiter nie (Menüeintrag grau mit Grund)
        let rz_node = Node::Folder(rz.id.clone());
        assert_eq!(crate::mainui::order_refusal(&app, &rz_node, false), Some(ro.clone()), "der Ordner selbst ist nur lesbar");
    }

    /// Benutzerverwaltung: wartet ein Ordnerschlüssel auf die Anmeldung eines Mitglieds, sagt es
    /// der Hinweis, und "Jetzt erneuern" nennt den Grund.
    #[test]
    fn users_dialog_shows_pending_rekey() {
        use crate::dialogs::users::UsersDlg;
        let (_g, mut app) = demo_app(None);
        let rz = protected_folder(&app).unwrap();
        let ops = app.db.file().unwrap();
        let id_of = |name: &str| ops.users().into_iter().find(|u| u.username == name).unwrap().id;
        let (editor, reader) = (id_of("bearbeiter"), id_of("leser"));
        ops.set_folder_access(&rz.id, true, vec![(editor.clone(), false), (reader.clone(), false)]).unwrap();
        // Altkonto ohne signierten Box-Schlüssel: der neue Schlüssel wartet auf seine Anmeldung
        rusqlite::Connection::open(ops.path()).unwrap().execute("UPDATE users SET box_sig = NULL WHERE username = 'bearbeiter'", []).unwrap();
        ops.update_user(&reader, "Leser", crate::dbfile::file::Role::Reader, crate::dbfile::file::AccountState::Blocked, Default::default()).unwrap();
        assert_eq!(ops.pending_rekey(), 1);
        let mut d = UsersDlg::new(&app);
        assert_eq!(d.pending_rekey, 1);
        let hint = tf(
            "Für {} Ordner wird der Schlüssel erneuert, sobald sich alle Mitglieder einmal angemeldet haben. Pausierte dafür kurz aktivieren.",
            "For {} folders the key is renewed as soon as all members have signed in once. Activate paused ones briefly for that.",
            &["1"],
        );
        let items = dialog_items(&mut app, crate::dialogs::users::open_users);
        assert!(items.iter().any(|i| i.0 == hint), "Hinweis: {items:?}");
        d.retry_rekey(&mut app);
        assert_eq!(d.pending_rekey, 1);
        assert_eq!(d.rekey_reasons.len(), 1);
        assert!(d.rekey_reasons[0].contains(&rz.name) && d.rekey_reasons[0].contains("bearbeiter"), "{:?}", d.rekey_reasons);
        // Auch im Logbuch
        let log = app.db.load_log("2000-01-01", "2100-01-01");
        assert!(log.iter().any(|e| e.message.contains("bearbeiter") && e.message.contains(&rz.name)), "Logbuch");
    }

    /// Schreibgeschützt geöffnet bleibt eine lange Beschreibung lesbar: der Bereich scrollt mit dem
    /// Mausrad, im Verbindungs- wie im Ordnerdialog.
    #[test]
    fn read_only_description_scrolls() {
        let (_g, mut app) = demo_app(Some("leser"));
        let long: String = (1..=200).map(|i| format!("Zeile {i}\n")).collect();
        let id = app.conns.iter().find(|c| !c.deleted).unwrap().id.clone();
        app.conn_mut(&id).unwrap().description = long.clone();
        app.folder_mut(ROOT_FOLDER).unwrap().description = long.clone();
        let opens: [(&str, Box<dyn Fn(&mut App)>); 2] =
            [("Verbindung", Box::new(move |a: &mut App| crate::dialogs::conn_edit::open_edit(a, &id))), ("Ordner", Box::new(|a: &mut App| crate::dialogs::folder_edit::open_edit(a, ROOT_FOLDER)))];
        for (what, open) in opens {
            let items = dialog_items(&mut app, |a| open(a));
            assert_eq!(item_disabled(&items, t("Speichern", "Save")), None, "{what}: nur ansehen");
            click_on(&mut app, t("Beschreibung", "Description"), egui::PointerButton::Primary);
            let text = |app: &mut App| ui_frame(app, Vec::new()).into_iter().find(|(l, _, _)| l.starts_with("Zeile 1\nZeile 2")).map(|(_, d, r)| (d, r));
            let (disabled, before) = text(&mut app).unwrap_or_else(|| panic!("{what}: Beschreibung sichtbar"));
            assert!(disabled, "{what}: Text nicht bearbeitbar");
            let at = egui::pos2(before.center().x, before.top() + 40.0);
            ui_frame(&mut app, vec![egui::Event::PointerMoved(at)]);
            let wheel = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, -20.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            };
            ui_frame(&mut app, vec![wheel]);
            for _ in 0..30 {
                ui_frame(&mut app, Vec::new());
            }
            let (_, after) = text(&mut app).unwrap();
            assert!(after.top() < before.top() - 50.0, "{what}: gescrollt ({} -> {})", before.top(), after.top());
        }
    }

    /// Ein Leser verbindet und trennt: Zuletzt verbunden, Benutzer und Verbindungszeit (auch
    /// "Zurücksetzen" im Serverlog) laufen über `save_conn`, bleiben lokal und scheitern nie an
    /// der Rolle, an einer Datei wie an einer Server-Datenbank, dort auch offline.
    #[test]
    fn reader_usage_data_saves_locally() {
        fn usage(app: &mut App, what: &str) {
            let mut c = app.conns.iter().find(|c| !c.deleted).cloned().expect("Verbindung");
            c.last_connection = Some(crate::db::now_stamp());
            c.last_user = "benutzer".into();
            c.con_time += 42;
            c.last_con_time = 42;
            app.save_conn(c.clone());
            assert!(app.new_dialogs.is_empty(), "{what}: keine Fehlermeldung: {}", app.new_dialogs.len());
            app.reload_all();
            let got = app.conn(&c.id).unwrap();
            assert_eq!((got.last_user.as_str(), got.con_time), ("benutzer", c.con_time), "{what}: gespeichert");
            let mut r = got.clone();
            r.last_connection = None;
            r.last_user.clear();
            r.con_time = 0;
            r.last_con_time = 0;
            app.save_conn(r);
            assert!(app.new_dialogs.is_empty(), "{what}: Zurücksetzen ohne Meldung");
        }
        let (g, mut app) = demo_app(Some("leser"));
        usage(&mut app, "Datei");
        drop(app);
        drop(g);
        // Server: Leser anlegen, als Leser anmelden, Pflichtwechsel erledigen
        let (mut app, mut srv, _g) = server_app(false);
        srv.add_connection("DC01");
        server_login(&mut app, 0, false);
        app.db.file().unwrap().add_user("leser", "Leser", crate::dbfile::file::Role::Reader, crate::dbfile::file::Required::default(), START).unwrap();
        app.close_db();
        let i = app.db_reg.add_server(&srv.url(), crate::testutil::SERVER_DB, "leser");
        app.open_server_entry(i);
        app.login.as_mut().expect("Anmeldebildschirm").password = START.into();
        app.login_submit_blocking();
        assert!(app.db_ready(), "{:?}", app.login.as_ref().and_then(|l| l.error.clone()));
        app.change_own_password(START, "neues-kennwort-1").unwrap();
        app.new_dialogs.clear();
        app.dialogs.clear();
        assert!(!app.can_edit() && app.db.remote().is_some());
        usage(&mut app, "Server");
        srv.stop();
        poll_until(&mut app, is_offline);
        usage(&mut app, "Server offline");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Server-Datenbank offline (Cache-Kopie, nur lesend): auch ein Administrator bearbeitet nichts,
    /// bis der Server wieder da ist.
    #[test]
    fn offline_readonly_blocks_editing() {
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        assert!(app.can_edit() && app.is_admin());
        srv.stop();
        poll_until(&mut app, is_offline);
        assert!(!app.can_edit() && !app.is_admin(), "offline nur lesend");
        let items = dialog_items(&mut app, |a| crate::dialogs::folder_edit::open_edit(a, ROOT_FOLDER));
        assert_eq!(item_disabled(&items, t("Speichern", "Save")), None, "{items:?}");
        srv.restart();
        poll_until(&mut app, |a| !is_offline(a));
        assert!(app.can_edit() && app.is_admin());
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Server-Datenbank offline (nur lesend): Optionen > SSH-Schlüssel und der Toolbar-Knopf
    /// öffnen den Tab trotzdem, es geht um Dateien des Windows-Benutzers, nicht um die Datenbank.
    #[test]
    fn ssh_keys_usable_offline() {
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        srv.stop();
        poll_until(&mut app, is_offline);
        assert!(app.read_only() && !app.can_edit());
        let ssh = t("SSH-Schlüssel", "SSH keys");
        let ssh_tabs = |app: &App| app.tabs.iter().filter(|t| matches!(t, Tab::View(v) if v.key() == crate::tabs::ssh_keys::KEY)).count();
        app.set_cfg_bool("ToolbarQuickConnect", false);
        click_on(&mut app, ssh, egui::PointerButton::Primary);
        assert_eq!(ssh_tabs(&app), 1, "Toolbar-Knopf offline");
        app.tabs.clear();
        app.active_tab = 0;
        app.set_cfg_bool("ToolbarSshKeys", false);
        click_on(&mut app, t("Optionen", "Options"), egui::PointerButton::Primary);
        click_on(&mut app, ssh, egui::PointerButton::Primary);
        assert_eq!(ssh_tabs(&app), 1, "Menüpunkt offline");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Neue Schlüsseldatei an einer Server-Datenbank, Server weg: der Server kann den Wechsel schon
    /// übernommen haben, die Datei bleibt unter ihrem Zwischennamen liegen und die Meldung nennt
    /// den Pfad. Ist die Datenbank schon offline, wurde nichts gesendet: keine Datei bleibt.
    #[test]
    fn new_keyfile_kept_when_server_unreachable() {
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        let dir = test_dir().join("schluessel");
        std::fs::create_dir_all(&dir).unwrap();
        let files = |dir: &std::path::Path| std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect::<Vec<_>>();
        srv.stop();
        let err = app.create_own_keyfile(crate::testutil::PASSWORD, &dir.join("neu.key")).unwrap_err();
        let left = files(&dir);
        assert_eq!(left.len(), 1, "Zwischenstand bleibt: {err}");
        assert!(err.contains(&left[0].display().to_string()), "Pfad in der Meldung: {err}");
        assert!(is_offline(&app));
        let err = app.create_own_keyfile(crate::testutil::PASSWORD, &dir.join("zwei.key")).unwrap_err();
        assert_eq!(files(&dir), left, "offline nichts gesendet, nichts liegen gelassen: {err}");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Notfallschlüssel an einer Server-Datenbank, Server weg erst beim Hochladen: ob er den neuen
    /// Schlüssel schon hat, ist offen. Die neue Notfalldatei bleibt dann liegen (sie wäre sonst die
    /// einzige Kopie), Meldung und Logbuch sagen das. Danach offline, also sicher nichts gesendet:
    /// die neue Datei ist wieder weg.
    #[test]
    fn escrow_file_kept_when_upload_unclear() {
        use crate::dialogs::escrow::{set_up_to, unclear_text};
        let sec = std::time::Duration::from_secs;
        crate::server::http::set_test_limits(crate::server::http::Limits { connect: sec(1), api: sec(2), file: sec(3) });
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        let dir = test_dir().join("notfall");
        std::fs::create_dir_all(&dir).unwrap();
        let (first, second) = (dir.join("a.rdpmkey"), dir.join("b.rdpmkey"));
        app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
        let err = set_up_to(&mut app, &first, None).unwrap_err();
        assert!(first.exists(), "unklar: Datei bleibt: {err}");
        let fp = crate::dbfile::escrow::escrow_fingerprint(&crate::dbfile::escrow::parse_escrow_file(&std::fs::read(&first).unwrap()).unwrap().box_pub());
        assert!(err.contains(&unclear_text(&first.display().to_string(), &fp)), "Hinweis mit Pfad und Fingerabdruck: {err}");
        assert!(app.db.load_log("2000-01-01", "2100-01-01").iter().any(|l| l.message.contains(&fp)), "im Logbuch");
        // Jetzt offline: nichts gesendet, die neue Datei ist wieder weg
        assert!(is_offline(&app));
        let err = set_up_to(&mut app, &second, None).unwrap_err();
        assert!(!second.exists(), "sicher nicht eingetragen: gelöscht ({err})");
        assert!(!err.contains(&fp));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Bereich anlegen, Server weg beim Hochladen: der Bereich kann angekommen sein, seinen Code hat
    /// aber niemand gesehen. Die Meldung nennt den Weg zu einem neuen. Eine Ablehnung des Servers
    /// ist nicht unklar.
    #[test]
    fn create_area_unclear_when_server_unreachable() {
        use crate::dialogs::personal as p;
        let sec = std::time::Duration::from_secs;
        crate::server::http::set_test_limits(crate::server::http::Limits { connect: sec(1), api: sec(2), file: sec(3) });
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
        app.dialogs.clear();
        app.new_dialogs.clear();
        p::create(&mut app);
        let all: Vec<String> = app.new_dialogs.iter_mut().filter_map(|d| d.as_any().and_then(|a| a.downcast_mut::<MsgBox>()).map(|m| m.text.clone())).collect();
        assert!(all.iter().any(|m| m.contains(&p::unclear_create_text())), "Hinweis in der Meldung: {all:?}");
        let refused = Fault::new(Kind::Rejected, "nein");
        assert_eq!(p::unclear_upload(&mut app, refused), "nein");
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Neuer Wiederherstellungscode an einer Server-Datenbank, Server weg beim Hochladen: ob der
    /// neue Schlüssel samt Code schon am Server ist, ist unklar. Die Meldung sagt das und wie es
    /// weitergeht, das Logbuch auch, nie mit einem Code. Fehler vor dem Hochladen (Prüfung in der
    /// Datei, offline) bekommen keinen Hinweis.
    #[test]
    fn renew_code_unclear_when_server_unreachable() {
        use crate::dialogs::personal as p;
        let sec = std::time::Duration::from_secs;
        crate::server::http::set_test_limits(crate::server::http::Limits { connect: sec(1), api: sec(2), file: sec(3) });
        let (mut app, mut srv, _g) = server_app(false);
        server_login(&mut app, 0, false);
        app.db.file().unwrap().create_personal_area().expect("Bereich");
        app.reload_all();
        assert!(app.personal.is_some());
        // Ein Fehler vor jedem Schreiben (hier: nichts gesperrt) bekommt keinen Hinweis und kein
        // Logbuch, auch an der Server-Datenbank
        let e = app.db.file().unwrap().restore_personal_area_with_code("AAAA-BBBB").unwrap_err();
        assert_eq!(p::unclear_upload(&mut app, e.clone()), e.text);
        assert!(!app.db.load_log("2000-01-01", "2100-01-01").iter().any(|l| l.message.contains(&p::unclear_text())));
        // Der Server fällt erst beim Hochladen weg: dann ist unklar, ob er den neuen Stand hat
        app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
        let msgs = |app: &mut App| -> Vec<String> {
            app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).filter_map(|d| d.as_any().and_then(|a| a.downcast_mut::<MsgBox>()).map(|m| m.text.clone())).collect()
        };
        app.dialogs.clear();
        app.new_dialogs.clear();
        p::renew_code(&mut app);
        settled(&mut app);
        click_on(&mut app, t("Ja", "Yes"), egui::PointerButton::Primary);
        let all = msgs(&mut app);
        let err = all.iter().find(|m| m.contains(&p::unclear_text())).cloned().unwrap_or_else(|| panic!("Hinweis in der Meldung: {all:?}"));
        assert!(open_code(&mut app).is_none() && app.pending_code.is_none(), "kein Code: {err}");
        let logged = app.db.load_log("2000-01-01", "2100-01-01").iter().any(|e| e.message.contains(&p::unclear_text()));
        assert!(logged && app.status.contains(&p::unclear_text()), "Hinweis im Logbuch und in der Statuszeile");
        // Jetzt offline: nichts gesendet, kein Hinweis
        assert!(is_offline(&app));
        app.dialogs.clear();
        app.new_dialogs.clear();
        p::renew_code(&mut app);
        settled(&mut app);
        click_on(&mut app, t("Ja", "Yes"), egui::PointerButton::Primary);
        assert!(!msgs(&mut app).iter().any(|m| m.contains(&p::unclear_text())), "offline: {:?}", msgs(&mut app));
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(test_dir());
    }

    /// Zuordnungen auf Einträge außerhalb ihres Bereichs (Bereich ist weder der Ordner noch ein
    /// Vorfahr) zählen bei der Vererbung nicht. Die Speicherschicht lässt solche Zuordnungen hier
    /// noch zu (der Server prüft sie), der Test legt sie deshalb direkt an.
    #[test]
    fn inheritance_respects_scope() {
        let (mut app, _g) = test_app_with_data_dir();
        let a = Folder::new(ROOT_FOLDER, "A");
        let b = Folder::new(ROOT_FOLDER, "B");
        let mut x = Credential::new(Protocol::Rdp, true);
        x.name = "in A".into();
        x.scope = a.id.clone();
        let mut y = Credential::new(Protocol::Rdp, true);
        y.name = "Wurzel".into();
        let mut px = SettingProfile::new(Protocol::Rdp, true);
        px.scope = a.id.clone();
        let mut py = SettingProfile::new(Protocol::Rdp, true);
        py.name = "Wurzel".into();
        app.save_folder(a.clone());
        app.save_cred(x.clone());
        app.save_cred(y.clone());
        app.save_profile(px.clone());
        app.save_profile(py.clone());
        let mut b2 = b.clone();
        b2.credentials = vec![x.id.clone()];
        b2.settings = vec![px.id.clone()];
        app.save_folder(b2);
        assert!(app.in_scope(&a.id, &a.id) && app.in_scope(ROOT_FOLDER, &b.id) && !app.in_scope(&a.id, &b.id));
        let sub = Folder::new(&a.id, "A1");
        app.save_folder(sub.clone());
        assert!(app.in_scope(&a.id, &sub.id));
        // B erbt nichts aus A, die Wurzel hat noch nichts
        assert!(app.inherited_credential(&b.id, Protocol::Rdp).is_none());
        assert!(app.inherited_settings(&b.id, Protocol::Rdp).is_none());
        let mut root = app.folder(ROOT_FOLDER).cloned().unwrap();
        root.credentials = vec![y.id.clone()];
        root.settings = vec![py.id.clone()];
        app.save_folder(root);
        assert_eq!(app.inherited_credential(&b.id, Protocol::Rdp).map(|c| c.id), Some(y.id.clone()));
        // Unterhalb von A gilt die Zuordnung in A
        let mut a2 = app.folder(&a.id).cloned().unwrap();
        a2.credentials = vec![x.id.clone()];
        app.save_folder(a2);
        assert_eq!(app.inherited_credential(&sub.id, Protocol::Rdp).map(|c| c.id), Some(x.id.clone()));
        // Direkt zugeordnet, aber außerhalb: wie geerbt
        let mut c = Connection::new(&b.id, Protocol::Rdp);
        c.credential = Some(x.id.clone());
        c.setting = Some(px.id.clone());
        assert_eq!(app.effective_credential(&c).map(|c| c.id), Some(y.id.clone()));
        let mut root_data = py.data.clone();
        if let ProtoSettings::Rdp(r) = &mut root_data {
            r.resolution = "1234x567".into();
        }
        let mut py2 = py.clone();
        py2.data = root_data.clone();
        app.save_profile(py2);
        assert_eq!(app.effective_settings(&c), root_data);
        c.parent = sub.id.clone();
        assert_eq!(app.effective_credential(&c).map(|c| c.id), Some(x.id.clone()));
    }

    /// Ein übernommener persönlicher Bereich erbt nichts aus dem Team: die Vererbung endet an ihm
    /// wie am eigenen Bereich. Was in ihm selbst zugeordnet ist, gilt darin und darunter.
    #[test]
    fn taken_over_stops_inheritance() {
        let (mut app, _g) = test_app_with_data_dir();
        let mut team = Credential::new(Protocol::Rdp, true);
        team.name = "Team".into();
        app.save_cred(team.clone());
        let mut root = app.folder(ROOT_FOLDER).cloned().unwrap();
        root.credentials = vec![team.id.clone()];
        app.save_folder(root);
        let mut taken = Folder::new(ROOT_FOLDER, "Übernommen: ed (01.01.2027)");
        taken.taken_over = true;
        app.save_folder(taken.clone());
        let sub = Folder::new(&taken.id, "Unter");
        app.save_folder(sub.clone());
        let normal = Folder::new(ROOT_FOLDER, "Team-Ordner");
        app.save_folder(normal.clone());
        let mut c = Connection::new(&sub.id, Protocol::Rdp);
        c.name = "Alt-01".into();
        app.save_conn(c.clone());
        assert!(app.folder(&taken.id).is_some_and(|f| f.taken_over), "Feld gespeichert");
        for at in [&taken.id, &sub.id, &c.parent] {
            assert!(app.inherited_credential(at, Protocol::Rdp).is_none(), "{at}");
        }
        assert!(app.effective_credential(&c).is_none());
        // Gegenprobe: ein gewöhnlicher Ordner erbt aus der Wurzel
        assert_eq!(app.inherited_credential(&normal.id, Protocol::Rdp).map(|x| x.id), Some(team.id.clone()));
        // Eigene Zugangsdaten im übernommenen Ordner werden darin geerbt
        let mut own = Credential::new(Protocol::Rdp, true);
        own.name = "Eigene".into();
        own.scope = taken.id.clone();
        app.save_cred(own.clone());
        let mut t2 = app.folder(&taken.id).cloned().unwrap();
        t2.credentials = vec![own.id.clone()];
        app.save_folder(t2);
        assert_eq!(app.inherited_credential(&c.parent, Protocol::Rdp).map(|x| x.id), Some(own.id.clone()));
        assert_eq!(app.effective_credential(&c).map(|x| x.id), Some(own.id));
    }

    /// Direkte Zuordnungen auf Team-Einträge (Bereich Wurzel), die im Bereich gesetzt wurden,
    /// wirken auch nach der Übernahme nicht: sie zählen als "Erben", und die Vererbung endet am
    /// Ordner. Zuordnungen auf Einträge des übernommenen Ordners wirken. Die Auswahl bietet dort
    /// die Wurzel nicht an.
    #[test]
    fn taken_over_ignores_team_assignments() {
        let (mut app, _g) = test_app_with_data_dir();
        let mut team = Credential::new(Protocol::Rdp, true);
        team.name = "Team".into();
        app.save_cred(team.clone());
        let mut prof = SettingProfile::new(Protocol::Rdp, true);
        prof.name = "Team-Profil".into();
        if let ProtoSettings::Rdp(r) = &mut prof.data {
            r.resolution = "1234x567".into();
        }
        app.save_profile(prof.clone());
        let area = Folder::new(ROOT_FOLDER, "Bereich");
        app.save_folder(area.clone());
        let sub = Folder::new(&area.id, "Unter");
        app.save_folder(sub.clone());
        let mut c = Connection::new(&sub.id, Protocol::Rdp);
        c.name = "Alt-01".into();
        c.credential = Some(team.id.clone());
        c.setting = Some(prof.id.clone());
        app.save_conn(c.clone());
        // Gegenprobe vor der Übernahme (hier ein gewöhnlicher Team-Ordner): die Zuordnung wirkt
        assert_eq!(app.effective_credential(&c).map(|x| x.id), Some(team.id.clone()));
        assert_eq!(app.effective_settings(&c), prof.data);
        let mut taken = app.folder(&area.id).cloned().unwrap();
        taken.taken_over = true;
        app.save_folder(taken);
        for at in [&area.id, &sub.id] {
            assert!(!app.in_scope(ROOT_FOLDER, at) && !app.in_scope("", at), "{at}");
            assert!(app.in_scope(&area.id, at), "{at}");
            assert!(app.cred_choices(None, at).is_empty() && app.profile_choices(None, at).is_empty(), "{at}");
            assert!(!app.scope_choices(at).iter().any(|s| s.0 == root_scope()), "{at}");
            assert_eq!(app.default_scope(at), area.id, "{at}");
        }
        assert!(app.effective_credential(&c).is_none());
        assert_eq!(app.effective_settings(&c), ProtoSettings::default_for(Protocol::Rdp));
        assert_eq!((app.cred_source(&c), app.settings_source(&c)), (Source::Inherit, Source::Inherit));
        // Einträge des übernommenen Ordners, direkt zugeordnet, wirken
        let mut own = Credential::new(Protocol::Rdp, true);
        own.name = "Eigene".into();
        own.scope = area.id.clone();
        app.save_cred(own.clone());
        let mut c2 = c.clone();
        c2.credential = Some(own.id.clone());
        assert_eq!(app.effective_credential(&c2).map(|x| x.id), Some(own.id.clone()));
        assert_eq!(app.cred_source(&c2), Source::Group);
        // Im Team gilt die Wurzel weiter
        assert!(app.in_scope(ROOT_FOLDER, ROOT_FOLDER));
        let mut t = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        t.credential = Some(team.id.clone());
        assert_eq!(app.effective_credential(&t).map(|x| x.id), Some(team.id));
    }

    /// Die Sprungliste gilt als veraltet, sobald eine ihrer Verbindungen nicht mehr sichtbar ist
    /// (etwa nach einem Entzug) oder anders heißt; vor dem ersten Aufbau und ohne Änderung nicht.
    #[test]
    fn jump_list_stale_after_reload() {
        let (_g, mut app) = demo_app(None);
        let rz = protected_folder(&app).expect("geschützter Ordner der Demo");
        let mut dc = app.conns.iter().find(|c| same_id(&c.parent, &rz.id)).cloned().unwrap();
        dc.jumplist = true;
        app.save_conn(dc.clone());
        assert!(!app.jump_stale(), "vor dem ersten Aufbau");
        app.jump_shown = Some(crate::jumplist::wanted(&app));
        app.reload_all();
        assert!(!app.jump_stale());
        app.conn_mut(&dc.id).unwrap().name = "Anders".into();
        assert!(app.jump_stale());
        app.conns.retain(|c| c.id != dc.id);
        assert!(app.jump_stale());
    }

    /// Auswahllisten bieten nur Gruppeneinträge an, deren Bereich an der Stelle liegt: in der
    /// Wurzel nichts aus dem geschützten Ordner, darin und darunter schon, Wurzel-Einträge überall.
    /// Die Quelle einer Verbindung zeigt eine Zuordnung außerhalb ihres Bereichs als "Erben".
    #[test]
    fn pickers_offer_only_in_scope() {
        let (_g, mut app) = demo_app(None);
        let rz = protected_folder(&app).expect("geschützter Ordner der Demo");
        let rz_cred = app.creds.iter().find(|c| same_id(&c.scope, &rz.id)).cloned().expect("Zugangsdaten im Ordner");
        let w11 = app.conns.iter().find(|c| c.name == "W11-PC").cloned().unwrap();
        let dc = app.conns.iter().find(|c| same_id(&c.parent, &rz.id)).cloned().unwrap();
        let root_cred = w11.credential.clone().unwrap();
        let mut rz_prof = SettingProfile::new(Protocol::Rdp, true);
        rz_prof.name = "RZ-Profil".into();
        rz_prof.scope = rz.id.clone();
        let mut root_prof = SettingProfile::new(Protocol::Rdp, true);
        root_prof.name = "Standard".into();
        app.save_profile(rz_prof.clone());
        app.save_profile(root_prof.clone());
        let sub = Folder::new(&rz.id, "Unterordner");
        app.save_folder(sub.clone());
        assert!(app.new_dialogs.is_empty(), "angelegt");
        let ids = |v: Vec<(String, String, Protocol)>| v.into_iter().map(|x| x.0.to_lowercase()).collect::<Vec<_>>();
        let has = |v: &[String], id: &str| v.contains(&id.to_lowercase());
        for proto in [None, Some(Protocol::Rdp)] {
            let (c_root, p_root) = (ids(app.cred_choices(proto, ROOT_FOLDER)), ids(app.profile_choices(proto, ROOT_FOLDER)));
            assert!(!has(&c_root, &rz_cred.id) && !has(&p_root, &rz_prof.id), "Wurzel: {c_root:?} {p_root:?}");
            assert!(has(&c_root, &root_cred) && has(&p_root, &root_prof.id), "Wurzel-Einträge in der Wurzel");
            for at in [&rz.id, &sub.id] {
                let (c, p) = (ids(app.cred_choices(proto, at)), ids(app.profile_choices(proto, at)));
                assert!(has(&c, &rz_cred.id) && has(&p, &rz_prof.id), "im Ordner: {c:?} {p:?}");
                assert!(has(&c, &root_cred) && has(&p, &root_prof.id), "Wurzel-Einträge auch im Ordner");
            }
        }
        // Andere Verbindungsart: nichts davon
        assert!(app.cred_choices(Some(Protocol::Vnc), &rz.id).is_empty());
        // Der Bereich steht am Namen, Wurzel-Einträge ohne
        let labels: Vec<String> = app.cred_choices(None, &rz.id).into_iter().map(|x| x.1).collect();
        assert!(labels.contains(&format!("RZ-Admin ({})", rz.name)), "{labels:?}");
        assert!(labels.contains(&"Domänen-Admin".to_string()), "{labels:?}");
        // Quelle in der Verbindung: außerhalb wie geerbt, innerhalb Gruppe
        let mut out = w11.clone();
        out.credential = Some(rz_cred.id.clone());
        out.setting = Some(rz_prof.id.clone());
        assert_eq!((app.cred_source(&out), app.settings_source(&out)), (Source::Inherit, Source::Inherit));
        let mut inside = dc.clone();
        inside.credential = Some(rz_cred.id.clone());
        inside.setting = Some(rz_prof.id.clone());
        assert_eq!((app.cred_source(&inside), app.settings_source(&inside)), (Source::Group, Source::Group));
        // Quick Connect liegt in der Wurzel: dort bietet die Rückfrage nichts aus dem Ordner an
        let (sets, creds) = crate::dialogs::quick_connect::choices(&app, Protocol::Rdp);
        let qc: Vec<String> = sets.into_iter().chain(creds).filter_map(|x| x.0.map(|id| id.to_lowercase())).collect();
        assert!(has(&qc, &root_cred) && has(&qc, &root_prof.id), "{qc:?}");
        assert!(!has(&qc, &rz_cred.id) && !has(&qc, &rz_prof.id), "{qc:?}");
    }

    // ---- Persönlicher Bereich ------------------------------------------------------

    /// Persönlicher Bereich des angemeldeten Demo-Kontos (hat schon ein eigenes Kennwort): der aus
    /// `seed_demo` oder, ohne, ein neu angelegter. Liefert seine ID; die App kennt ihn danach.
    fn make_area(app: &mut App) -> String {
        if app.db.file().unwrap().personal_area().is_none() {
            app.db.file().unwrap().create_personal_area().expect("Bereich anlegen");
        }
        app.reload_all();
        app.db.file().unwrap().personal_area().expect("Bereich offen")
    }

    /// Die Demo-Datenbank zusätzlich als `admin` (Kennwort der Demo), um als anderes Konto
    /// Team-Einträge anzulegen.
    fn demo_admin(app: &App) -> crate::dbfile::store::FileStore {
        let demo = app.demo.as_ref().expect("Demo");
        let login = crate::dbfile::file::Login { password: "demo".into(), ..Default::default() };
        let (file, _) = crate::dbfile::file::DbFile::open(&demo.file, "admin", &login).unwrap();
        let local = crate::dbfile::local::LocalState::open(&demo.dir, &file.db_id()).unwrap();
        crate::dbfile::store::FileStore::new(file, local)
    }

    /// Eine Verbindung im Bereich erbt nichts aus dem Team: weder Zugangsdaten noch Einstellungen
    /// noch Programme der Wurzel, und "Verbinden mit" bietet keine Team-Einträge an. Eine direkte
    /// Zuordnung eines Team-Eintrags wirkt dort nicht. Gegenprobe im Team und mit einem
    /// Gruppeneintrag des Bereichs.
    #[test]
    fn personal_connection_inherits_nothing_from_team() {
        let (_g, mut app) = demo_app(None);
        let dom = app.creds.iter().find(|c| c.name == "Domänen-Admin").cloned().expect("Demo-Zugangsdaten");
        let mut prof = SettingProfile::new(Protocol::Rdp, true);
        prof.name = "Team-Profil".into();
        if let ProtoSettings::Rdp(r) = &mut prof.data {
            r.resolution = "1234x567".into();
        }
        app.save_profile(prof.clone());
        let ping = app.db.save_app(&ExtApp { name: "Ping".into(), path: "ping.exe".into(), ..Default::default() }).unwrap();
        let mut root = app.folder(ROOT_FOLDER).cloned().unwrap();
        root.credentials = vec![dom.id.clone()];
        root.settings = vec![prof.id.clone()];
        root.apps_before = vec![ping];
        root.apps_after = vec![ping];
        app.save_folder(root);
        let area = make_area(&mut app);
        let sub = Folder::new(&area, "Privat");
        app.save_folder(sub.clone());
        assert!(app.in_personal(&area) && app.in_personal(&sub.id) && !app.in_personal(ROOT_FOLDER));
        let mut c = Connection::new(&sub.id, Protocol::Rdp);
        c.name = "Privat-01".into();
        app.save_conn(c.clone());
        // Im Bereich: nichts aus dem Team
        for at in [&area, &sub.id] {
            assert!(app.inherited_credential(at, Protocol::Rdp).is_none(), "{at}");
            assert!(app.inherited_settings(at, Protocol::Rdp).is_none(), "{at}");
            assert!(app.cred_choices(None, at).is_empty() && app.profile_choices(None, at).is_empty(), "{at}");
        }
        assert!(app.effective_credential(&c).is_none());
        assert_eq!(app.effective_settings(&c), ProtoSettings::default_for(Protocol::Rdp));
        assert!(app.effective_apps(&c, true).is_empty() && app.effective_apps(&c, false).is_empty());
        assert!(app.build_spec(&c, None).password.is_empty());
        let mut direct = c.clone();
        direct.credential = Some(dom.id.clone());
        direct.setting = Some(prof.id.clone());
        assert!(app.effective_credential(&direct).is_none());
        assert_eq!((app.cred_source(&direct), app.settings_source(&direct)), (Source::Inherit, Source::Inherit));
        // Gegenprobe im Team: die Wurzel vererbt
        let mut team = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        team.name = "Team-01".into();
        assert_eq!(app.effective_credential(&team).map(|x| x.id), Some(dom.id.clone()));
        assert_eq!(app.effective_settings(&team), prof.data);
        assert_eq!(app.effective_apps(&team, true).len(), 1);
        // Ein Gruppeneintrag des Bereichs, dort zugeordnet, wirkt darin
        let mut mine = Credential::new(Protocol::Rdp, true);
        mine.name = "Privat-Konto".into();
        mine.scope = area.clone();
        app.save_cred(mine.clone());
        let mut a = app.folder(&area).cloned().unwrap();
        a.credentials = vec![mine.id.clone()];
        app.save_folder(a);
        assert!(app.new_dialogs.is_empty() && app.dialogs.is_empty(), "gespeichert");
        assert_eq!(app.effective_credential(&c).map(|x| x.id), Some(mine.id.clone()));
        let choices: Vec<String> = app.cred_choices(None, &sub.id).into_iter().map(|x| x.0).collect();
        assert_eq!(choices, vec![mine.id.clone()]);
    }

    /// Einträge mit Bereich im persönlichen Bereich passen nur darin, Wurzel-Einträge passen dort
    /// nicht. Auswahl und Vorgabe des Bereichs bleiben darin.
    #[test]
    fn personal_scope_stays_inside() {
        let (_g, mut app) = demo_app(Some("leser"));
        let area = make_area(&mut app);
        let sub = Folder::new(&area, "Unter");
        app.save_folder(sub.clone());
        let mut g = Credential::new(Protocol::Rdp, true);
        g.name = "Privat-Gruppe".into();
        g.scope = area.clone();
        app.save_cred(g.clone());
        assert!(app.new_dialogs.is_empty() && app.dialogs.is_empty(), "Leser schreibt im Bereich");
        assert!(app.in_scope(&area, &area) && app.in_scope(&area, &sub.id));
        assert!(!app.in_scope(&area, ROOT_FOLDER));
        assert!(!app.in_scope(ROOT_FOLDER, &sub.id) && !app.in_scope("", &sub.id) && !app.in_scope(ROOT_FOLDER, &area));
        assert!(app.in_scope(ROOT_FOLDER, ROOT_FOLDER) && app.in_scope(&sub.id, &sub.id));
        let ids = |v: Vec<(String, String, Protocol)>| v.into_iter().map(|x| x.0).collect::<Vec<_>>();
        assert_eq!(ids(app.cred_choices(None, &sub.id)), vec![g.id.clone()]);
        assert!(!ids(app.cred_choices(None, ROOT_FOLDER)).contains(&g.id));
        // Bereich wählen: im Bereich nur er, im Team nie
        let scopes = |at: &str| app.scope_choices(at).into_iter().map(|x| x.0.to_lowercase()).collect::<Vec<_>>();
        assert_eq!(scopes(&sub.id), vec![area.to_lowercase()]);
        assert_eq!(scopes(&area), vec![area.to_lowercase()]);
        assert!(scopes(ROOT_FOLDER).is_empty(), "Leser im Team: nichts");
        assert!(same_id(&app.default_scope(&sub.id), &area) && same_id(&app.default_scope(&area), &area));
        assert!(same_id(&app.default_scope(ROOT_FOLDER), ROOT_FOLDER));
    }

    /// Ein Leser fügt eine Team-Verbindung mit eigenen Zugangsdaten und Einstellungen in seinen
    /// Bereich ein: die Kopie hat keine davon, im Bereich entsteht keine Zugangsdatenzeile, das
    /// Kennwort ist dort nirgends zu sehen.
    #[test]
    fn copy_into_personal_drops_team_credentials() {
        use crate::store::Store;
        let (_g, mut app) = demo_app(Some("leser"));
        let admin = demo_admin(&app);
        let mut own = Credential::new(Protocol::Rdp, false);
        own.username = "team-user".into();
        own.password = "team-geheim".into();
        own.extra.save_password = true;
        admin.save_credential(&own).unwrap();
        let own_p = SettingProfile::new(Protocol::Rdp, false);
        admin.save_setting_profile(&own_p).unwrap();
        let mut tc = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        tc.name = "Team-Server".into();
        tc.credential = Some(own.id.clone());
        tc.setting = Some(own_p.id.clone());
        admin.save_connection(&tc).unwrap();
        drop(admin);
        let area = make_area(&mut app);
        assert!(app.conn(&tc.id).is_some(), "Leser sieht die Team-Verbindung");
        let (creds, profs) = (app.db.load_credentials().len(), app.db.load_settings().len());
        app.clipboard_conn = Some(tc.id.clone());
        crate::mainui::paste_into(&mut app, &area);
        app.reload_all();
        let copy = app.conns.iter().find(|c| same_id(&c.parent, &area) && c.name.starts_with("Team-Server")).cloned().expect("Kopie im Bereich");
        assert_eq!((copy.credential.clone(), copy.setting.clone()), (None, None));
        assert_eq!((app.db.load_credentials().len(), app.db.load_settings().len()), (creds, profs), "keine neue Zeile");
        assert!(!app.db.load_credentials().iter().any(|c| app.in_personal(&c.scope)));
        assert!(app.effective_credential(&copy).is_none());
        let spec = app.build_spec(&copy, None);
        assert!(spec.password.is_empty() && spec.username.is_empty());
        // Die Vorlage bleibt, wie sie war
        let orig = app.conn(&tc.id).cloned().unwrap();
        assert_eq!((orig.credential, orig.setting, orig.parent.as_str()), (Some(own.id.clone()), Some(own_p.id.clone()), ROOT_FOLDER));
        // Kopie im Bereich: eigene Einträge gehen mit
        let mut mine = Credential::new(Protocol::Rdp, false);
        mine.password = "privat-geheim".into();
        mine.extra.save_password = true;
        mine.scope = area.clone();
        app.save_cred(mine.clone());
        let mut pc = copy.clone();
        pc.credential = Some(mine.id.clone());
        app.save_conn(pc.clone());
        app.clipboard_conn = Some(pc.id.clone());
        crate::mainui::paste_into(&mut app, &area);
        app.reload_all();
        let second = app.conns.iter().filter(|c| same_id(&c.parent, &area) && c.name.starts_with("Team-Server")).find(|c| c.id != pc.id && c.id != copy.id).cloned().expect("zweite Kopie");
        let cred = second.credential.as_deref().and_then(|id| app.cred(id)).cloned().expect("eigene Zugangsdaten kopiert");
        assert!(cred.id != mine.id && same_id(&cred.scope, &area) && cred.password == "privat-geheim");
    }

    /// Leser sehen Kennwörter nur im eigenen Bereich: dort tragen die Startdaten das Kennwort
    /// samt Erlaubnis, im Team nicht.
    #[test]
    fn reader_sees_passwords_only_in_own_area() {
        let (_g, mut app) = demo_app(Some("leser"));
        assert!(!app.may_reveal_in(ROOT_FOLDER));
        let area = make_area(&mut app);
        let sub = Folder::new(&area, "Unter");
        app.save_folder(sub.clone());
        assert!(app.may_reveal_in(&area) && app.may_reveal_in(&sub.id));
        assert!(!app.may_reveal_in(ROOT_FOLDER) && !app.may_reveal_in(""));
        let mut cred = Credential::new(Protocol::Rdp, false);
        cred.username = "ich".into();
        cred.password = "privat-geheim".into();
        cred.extra.save_password = true;
        cred.scope = sub.id.clone();
        app.save_cred(cred.clone());
        let mut c = Connection::new(&sub.id, Protocol::Rdp);
        c.name = "Privat".into();
        c.credential = Some(cred.id.clone());
        app.save_conn(c.clone());
        assert!(app.new_dialogs.is_empty() && app.dialogs.is_empty(), "gespeichert");
        let spec = app.build_spec(&c, None);
        assert!(spec.may_reveal && spec.password == "privat-geheim");
        let w11 = app.conns.iter().find(|c| c.name == "W11-PC").cloned().unwrap();
        assert!(!app.build_spec(&w11, None).may_reveal);
    }

    // ---- Persönlicher Bereich in der Oberfläche ----------------------------------------

    /// Ordner aufklappen (Wurzel und Bereich), damit ihr Inhalt im Baum steht.
    fn expand(app: &mut App, ids: &[&str]) {
        for id in ids {
            if let Some(f) = app.folder_mut(id) {
                f.expanded = true;
            }
        }
    }

    /// Ein paar Bilder ohne Eingabe, dann die sichtbaren Elemente.
    fn settled(app: &mut App) -> Vec<(String, bool, egui::Rect)> {
        for _ in 0..3 {
            ui_frame(app, Vec::new());
        }
        ui_frame(app, Vec::new())
    }

    fn top_of(items: &[(String, bool, egui::Rect)], label: &str) -> Option<f32> {
        items.iter().find(|(l, _, _)| l == label).map(|(_, _, r)| r.top())
    }

    fn esc(app: &mut App) {
        ui_frame(app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
    }

    /// Im Baum steht der eigene Bereich als eigener Abschnitt über "Verbindungen", mit seinem
    /// Inhalt; im Team-Baum kommt er nicht noch einmal vor. Ohne Bereich kein Abschnitt, und ein
    /// Administrator sieht nur seinen eigenen.
    #[test]
    fn tree_shows_personal_section_on_top() {
        let (_g, mut app) = demo_app(Some("leser"));
        let area = app.personal.clone().expect("Demo: Bereich des Lesers");
        let area_name = app.folder(&area).unwrap().name.clone();
        let root_name = app.folder(ROOT_FOLDER).unwrap().name.clone();
        let mine = app.conns.iter().find(|c| app.in_personal(&c.parent)).map(|c| c.name.clone()).expect("Demo: Verbindung im Bereich");
        expand(&mut app, &[ROOT_FOLDER, &area]);
        let items = settled(&mut app);
        let (p, v, c) = (top_of(&items, &area_name), top_of(&items, &root_name), top_of(&items, &mine));
        assert!(p.is_some() && v.is_some() && c.is_some(), "{items:?}");
        assert!(p < c && c < v, "Persönlich {p:?}, darin {c:?}, Verbindungen {v:?}");
        assert_eq!(items.iter().filter(|(l, _, _)| *l == area_name).count(), 1, "nur einmal: {items:?}");
        assert!(top_of(&items, "W11-PC").is_some_and(|w| w > v.unwrap()), "Team darunter");
        drop(app);
        drop(_g);
        // Ohne Bereich kein Abschnitt
        let (_g, mut app) = demo_app(Some("bearbeiter"));
        assert!(app.personal.is_none());
        expand(&mut app, &[ROOT_FOLDER]);
        let items = settled(&mut app);
        assert!(top_of(&items, &area_name).is_none(), "{items:?}");
        assert!(top_of(&items, &mine).is_none());
        drop(app);
        drop(_g);
        // Administrator: nur der eigene
        let (_g, mut app) = demo_app(None);
        let own = app.personal.clone().expect("Demo: Bereich des Administrators");
        expand(&mut app, &[ROOT_FOLDER, &own]);
        let items = settled(&mut app);
        assert_eq!(items.iter().filter(|(l, _, _)| *l == area_name).count(), 1, "{items:?}");
        assert!(top_of(&items, &mine).is_none(), "Bereich des Lesers unsichtbar");
        let admin_conn = app.conns.iter().find(|c| app.in_personal(&c.parent)).map(|c| c.name.clone()).expect("Verbindung im eigenen Bereich");
        assert!(top_of(&items, &admin_conn).is_some_and(|y| y < top_of(&items, &root_name).unwrap()));
    }

    /// Ein Leser legt im eigenen Bereich an, im Team nicht. Der Bereich selbst lässt sich weder
    /// löschen noch umbenennen, Rechte am Ordner gibt es dort nie (auch nicht für Administratoren).
    #[test]
    fn reader_menus_enabled_in_own_area() {
        let (_g, mut app) = demo_app(Some("leser"));
        let area = app.personal.clone().expect("Bereich");
        let area_name = app.folder(&area).unwrap().name.clone();
        expand(&mut app, &[ROOT_FOLDER, &area]);
        let items = right_click(&mut app, &area_name);
        assert_eq!(item_disabled(&items, t("Neu", "New")), Some(false), "Kontextmenü des Bereichs: {items:?}");
        assert_eq!(item_disabled(&items, t("Löschen", "Delete")), Some(true));
        assert_eq!(item_disabled(&items, t("Rechte am Ordner…", "Folder permissions…")), None);
        esc(&mut app);
        // Menü Bearbeiten mit dem Bereich als Auswahl
        app.selected = Some(Node::Folder(area.clone()));
        let items = click_on(&mut app, t("Bearbeiten", "Edit"), egui::PointerButton::Primary);
        for l in [t("Neue Verbindung ...", "New connection ..."), t("Neuer Ordner ...", "New folder ...")] {
            assert_eq!(item_disabled(&items, l), Some(false), "{l}: {items:?}");
        }
        for l in [t("Umbenennen", "Rename"), t("Löschen", "Delete")] {
            assert_eq!(item_disabled(&items, l), Some(true), "{l}");
        }
        esc(&mut app);
        // Im Team aus
        let root_name = app.folder(ROOT_FOLDER).unwrap().name.clone();
        let items = right_click(&mut app, &root_name);
        assert_eq!(item_disabled(&items, t("Neu", "New")), Some(true), "Team: {items:?}");
        esc(&mut app);
        app.selected = Some(Node::Folder(ROOT_FOLDER.into()));
        let items = click_on(&mut app, t("Bearbeiten", "Edit"), egui::PointerButton::Primary);
        assert_eq!(item_disabled(&items, t("Neue Verbindung ...", "New connection ...")), Some(true), "{items:?}");
        esc(&mut app);
        // Ordner im Bereich: löschen und umbenennen geht, Rechte nicht
        let sub = Folder::new(&area, "Privat-Unter");
        app.save_folder(sub.clone());
        assert!(app.new_dialogs.is_empty() && app.dialogs.is_empty(), "Leser legt im Bereich an");
        expand(&mut app, &[ROOT_FOLDER, &area]);
        let items = right_click(&mut app, "Privat-Unter");
        assert_eq!(item_disabled(&items, t("Löschen", "Delete")), Some(false), "{items:?}");
        assert_eq!(item_disabled(&items, t("Rechte am Ordner…", "Folder permissions…")), None);
        esc(&mut app);
        // Ordnerdialog des Bereichs: der Name ist gesperrt, der eines Ordners darin nicht
        assert!(crate::dialogs::folder_edit::name_locked(&app, &area));
        assert!(!crate::dialogs::folder_edit::name_locked(&app, &sub.id));
        drop(app);
        drop(_g);
        // Administrator: Rechte am Team-Ordner ja, am eigenen Bereich nie
        let (_g, mut app) = demo_app(None);
        let own = app.personal.clone().expect("Bereich");
        expand(&mut app, &[ROOT_FOLDER, &own]);
        let items = right_click(&mut app, &area_name);
        assert_eq!(item_disabled(&items, t("Rechte am Ordner…", "Folder permissions…")), None, "eigener Bereich: {items:?}");
        esc(&mut app);
        let items = right_click(&mut app, t("Rechenzentrum", "Data center"));
        assert_eq!(item_disabled(&items, t("Rechte am Ordner…", "Folder permissions…")), Some(false), "Team-Ordner: {items:?}");
        assert!(!crate::dialogs::access::may_open(&app, &own));
    }

    /// Eine Team-Verbindung in den Bereich ziehen: abgelehnt mit dem Grund, nichts verschoben.
    /// Eine Kopie geht, mit kurzem Hinweis, dass Zugangsdaten und Einstellungen des Teams
    /// nicht mitkommen.
    #[test]
    fn drag_team_into_area_refused() {
        let (_g, mut app) = demo_app(None);
        let area = app.personal.clone().expect("Bereich");
        let w11 = app.conns.iter().find(|c| c.name == "W11-PC").cloned().unwrap();
        crate::mainui::move_node(&mut app, Node::Conn(w11.id.clone()), &area);
        app.reload_all();
        assert!(same_id(&app.conn(&w11.id).unwrap().parent, ROOT_FOLDER), "nicht verschoben");
        let items = settled(&mut app);
        let why = crate::dbfile::personal::team_into_area();
        assert!(items.iter().any(|(l, _, _)| l.contains(&why)), "Meldung: {items:?}");
        app.dialogs.clear();
        app.new_dialogs.clear();
        app.clipboard_conn = Some(w11.id.clone());
        crate::mainui::paste_into(&mut app, &area);
        let items = settled(&mut app);
        let note = crate::mainui::team_copy_note();
        assert!(items.iter().any(|(l, _, _)| l.contains(note)), "Hinweis: {items:?}");
        app.reload_all();
        let copy = app.conns.iter().find(|c| same_id(&c.parent, &area) && c.name.starts_with("W11-PC")).expect("Kopie im Bereich");
        assert!(copy.credential.is_none());
    }

    /// Kopie aus dem Bereich ins Team: eigene Zugangsdaten gehen samt Kennwort mit, dazu einmal
    /// der Hinweis, dass sie jetzt im Team lesbar sind. Ohne Zugangsdaten kein Hinweis.
    #[test]
    fn copy_area_to_team_notes_credentials() {
        let (_g, mut app) = demo_app(None);
        let area = app.personal.clone().expect("Bereich");
        let note = crate::mainui::area_copy_note();
        let mut mine = Credential::new(Protocol::Rdp, false);
        mine.password = "privat-geheim".into();
        mine.extra.save_password = true;
        mine.scope = area.clone();
        app.save_cred(mine.clone());
        let mut pc = Connection::new(&area, Protocol::Rdp);
        pc.name = "Privat-Server".into();
        pc.credential = Some(mine.id.clone());
        app.save_conn(pc.clone());
        let mut bare = Connection::new(&area, Protocol::Rdp);
        bare.name = "Privat-Ohne".into();
        app.save_conn(bare.clone());
        app.reload_all();
        let notes = |items: &[(String, bool, egui::Rect)]| items.iter().filter(|(l, _, _)| l.contains(note)).count();
        app.clipboard_conn = Some(pc.id.clone());
        crate::mainui::paste_into(&mut app, ROOT_FOLDER);
        let items = settled(&mut app);
        assert_eq!(notes(&items), 1, "Hinweis einmal: {items:?}");
        app.reload_all();
        let copy = app.conns.iter().find(|c| same_id(&c.parent, ROOT_FOLDER) && c.name.starts_with("Privat-Server")).cloned().expect("Kopie im Team");
        let cred = copy.credential.as_deref().and_then(|id| app.cred(id)).cloned().expect("Zugangsdaten kopiert");
        assert!(!app.in_personal(&cred.scope) && cred.password == "privat-geheim");
        app.dialogs.clear();
        app.new_dialogs.clear();
        app.clipboard_conn = Some(bare.id.clone());
        crate::mainui::paste_into(&mut app, ROOT_FOLDER);
        assert_eq!(notes(&settled(&mut app)), 0, "ohne Zugangsdaten kein Hinweis");
    }

    /// Leser leeren den Papierkorb ihres eigenen Bereichs: "Papierkorb leeren" ist an und
    /// entfernt nur dort; was im Team gelöscht ist, bleibt.
    #[test]
    fn reader_purges_own_area_only() {
        use crate::store::Store;
        let (_g, mut app) = demo_app(Some("leser"));
        let area = make_area(&mut app);
        let admin = demo_admin(&app);
        let mut tc = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        tc.name = "Team-Papierkorb".into();
        tc.deleted = true;
        admin.save_connection(&tc).unwrap();
        drop(admin);
        let mut pc = Connection::new(&area, Protocol::Rdp);
        pc.name = "Privat-Papierkorb".into();
        app.save_conn(pc.clone());
        app.reload_all();
        app.delete_node(&Node::Conn(pc.id.clone()));
        app.reload_all();
        assert!(app.conn(&pc.id).is_some_and(|c| c.deleted) && app.conn(&tc.id).is_some_and(|c| c.deleted));
        assert!(!app.can_edit() && crate::mainui::may_tidy(&app));
        let clean = t("Papierkorb leeren...", "Empty recycle bin...");
        let items = dialog_items(&mut app, |a| crate::dialogs::dbsettings::open_page(a, crate::dialogs::dbsettings::Page::Bin));
        assert_eq!(item_disabled(&items, clean), Some(false), "Leser mit Bereich: {items:?}");
        click_on(&mut app, clean, egui::PointerButton::Primary);
        click_on(&mut app, t("Ja", "Yes"), egui::PointerButton::Primary);
        app.reload_all();
        assert!(app.conn(&pc.id).is_none(), "im Bereich endgültig entfernt");
        assert!(app.conn(&tc.id).is_some_and(|c| c.deleted), "im Team bleibt es");
        assert!(demo_admin(&app).load_connections().iter().any(|c| c.id == tc.id));
    }

    /// Menü Sicherheit: anlegen nur ohne Bereich (und mit eigenem Schlüssel), danach erscheint der
    /// Wiederherstellungscode einmal; neuen Code nur bei offenem Bereich; wiederherstellen nur
    /// bei gesperrtem, wiederherstellbarem, und erst nach dem eigenen Kennwortwechsel.
    #[test]
    fn create_menu_states() {
        use crate::dialogs::personal as p;
        let konten = t("Sicherheit", "Security");
        // Bearbeiter ohne Bereich: anlegen an
        let (_g, mut app) = demo_app(Some("bearbeiter"));
        let items = click_on(&mut app, konten, egui::PointerButton::Primary);
        assert_eq!(item_disabled(&items, p::label_create()), Some(false), "{items:?}");
        assert_eq!(item_disabled(&items, p::label_restore()), None);
        assert_eq!(item_disabled(&items, p::label_new_code()), None);
        esc(&mut app);
        p::create(&mut app);
        let area = app.personal.clone().expect("angelegt");
        let items = settled(&mut app);
        assert_eq!(item_disabled(&items, p::code_saved()), Some(false), "Code-Dialog: {items:?}");
        let code = app.dialogs.iter_mut().find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<p::CodeDlg>()).map(|c| c.code.clone())).expect("Code");
        assert_eq!(code.len(), 32, "26 Zeichen in Vierergruppen: {code}");
        assert!(items.iter().any(|(l, _, _)| l == &code), "Code sichtbar");
        // Esc schließt ihn nicht, nur die Bestätigung
        esc(&mut app);
        assert!(settled(&mut app).iter().any(|(l, _, _)| l == p::code_saved()));
        click_on(&mut app, p::code_saved(), egui::PointerButton::Primary);
        assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty(), "geschlossen");
        let items = settled(&mut app);
        assert!(!items.iter().any(|(l, _, _)| l == &code), "nur einmal angezeigt");
        assert!(!log_messages(&app).iter().any(|e| e.contains(&code)), "nie im Logbuch");
        let items = click_on(&mut app, konten, egui::PointerButton::Primary);
        assert_eq!(item_disabled(&items, p::label_create()), Some(true), "schon da: {items:?}");
        assert_eq!(item_disabled(&items, p::label_new_code()), Some(false));
        assert_eq!(item_disabled(&items, p::label_restore()), None);
        esc(&mut app);
        assert!(same_id(&area, &app.personal.clone().unwrap()));
        drop(app);
        drop(_g);
        // Gesperrt (Reset durch den Administrator): anlegen aus, wiederherstellen erst nach dem
        // eigenen Kennwortwechsel
        let (_g, mut app) = demo_app(None);
        let leser = app.db.file().unwrap().users().into_iter().find(|u| u.username == "leser").unwrap().id;
        app.db.file().unwrap().reset_password(&leser, "start-kennwort-1").unwrap();
        let store = reopen_as(&app, "leser", "start-kennwort-1");
        app.db = Box::new(store);
        app.reload_all();
        assert!(matches!(app.db.file().unwrap().personal_state(), crate::dbfile::personal::PersonalState::Locked { recoverable: true, .. }));
        // Bis zum Pflichtwechsel ist das Menü ohnehin aus; ausgegraut mit Grund wären beide
        let m = p::area_menu(&app);
        assert!(m.create.is_some() && m.new_code.is_none() && m.discard.is_none());
        assert_eq!(m.restore, Some(Some(crate::dbfile::personal::need_own_key().text)), "erst nach dem Kennwortwechsel");
        let login = crate::dbfile::file::Login { password: "start-kennwort-1".into(), ..Default::default() };
        app.db.file().unwrap().change_own_password(&login, "leser-neu-1").unwrap();
        let items = click_on(&mut app, konten, egui::PointerButton::Primary);
        assert_eq!(item_disabled(&items, p::label_create()), Some(true), "{items:?}");
        assert_eq!(item_disabled(&items, p::label_restore()), Some(false), "{items:?}");
        assert_eq!(item_disabled(&items, p::label_discard()), None, "wiederherstellbar: kein eigener Verwerfen-Eintrag");
    }

    /// Meldungen im Logbuch.
    fn log_messages(app: &App) -> Vec<String> {
        app.db.load_log("2000-01-01", "2100-01-01").into_iter().map(|e| e.message).collect()
    }

    /// Die Demo-Datenbank als anderes Konto mit diesem Kennwort.
    fn reopen_as(app: &App, user: &str, pw: &str) -> crate::dbfile::store::FileStore {
        let demo = app.demo.as_ref().expect("Demo");
        let login = crate::dbfile::file::Login { password: pw.into(), ..Default::default() };
        let (file, _) = crate::dbfile::file::DbFile::open(&demo.file, user, &login).unwrap();
        let local = crate::dbfile::local::LocalState::open(&demo.dir, &file.db_id()).unwrap();
        crate::dbfile::store::FileStore::new(file, local)
    }

    /// Wiederherstellen-Dialog: mit dem Code (Schreibweise egal) ist der Bereich wieder offen.
    /// Ohne jeden Weg erklärt er das und bietet nach ausdrücklicher Rückfrage das Verwerfen an,
    /// danach lässt sich ein neuer anlegen.
    #[test]
    fn restore_dialog_code_and_discard() {
        use crate::dbfile::personal::PersonalState;
        use crate::dialogs::personal as p;
        let (_g, mut app) = demo_app(None);
        let leser = app.db.file().unwrap().users().into_iter().find(|u| u.username == "leser").unwrap().id;
        // Neuen Code als Leser erzeugen (über das Menü, mit Rückfrage)
        app.db = Box::new(reopen_as(&app, "leser", DEMO_USER_PASSWORD));
        app.reload_all();
        p::renew_code(&mut app);
        let items = settled(&mut app);
        assert!(items.iter().any(|(l, _, _)| l.contains(p::renew_warning())), "Rückfrage: {items:?}");
        // Die Rückfrage sagt, was der alte Code danach noch öffnet: ältere Kopien, nichts Neues
        assert!(p::renew_warning().contains(t("nur noch ältere Kopien", "only opens older copies")));
        click_on(&mut app, t("Ja", "Yes"), egui::PointerButton::Primary);
        let code = app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<p::CodeDlg>()).map(|c| c.code.clone())).expect("neuer Code");
        app.dialogs.clear();
        app.new_dialogs.clear();
        // Reset durch den Administrator, dann der eigene Kennwortwechsel
        let admin = demo_admin(&app);
        admin.db().reset_password(&leser, "start-kennwort-1").unwrap();
        let as_reader = reopen_as(&app, "leser", "start-kennwort-1");
        as_reader.db().change_own_password(&crate::dbfile::file::Login { password: "start-kennwort-1".into(), ..Default::default() }, "leser-neu-1").unwrap();
        app.db = Box::new(as_reader);
        app.reload_all();
        assert!(app.personal.is_none());
        let items = dialog_items(&mut app, p::open_restore);
        assert_eq!(item_disabled(&items, p::restore_button()), Some(false), "{items:?}");
        assert!(top_of(&items, p::via_keyfile()).is_none(), "keine Schlüsseldatei hinterlegt: {items:?}");
        let typed = code.to_lowercase().replace('-', " ");
        app.dialogs.iter_mut().find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<p::RestoreDlg>())).unwrap().code = typed;
        click_on(&mut app, p::restore_button(), egui::PointerButton::Primary);
        assert!(app.personal.is_some(), "wieder offen: {:?}", settled(&mut app));
        assert!(app.conns.iter().any(|c| app.in_personal(&c.parent)), "Inhalt wieder da");
        assert!(app.dialogs.is_empty(), "Dialog zu");
        // Ohne jeden Weg: erklären, verwerfen erst nach Rückfrage
        admin.db().reset_password(&leser, "start-kennwort-2").unwrap();
        let db = rusqlite::Connection::open(&app.demo.as_ref().unwrap().file).unwrap();
        db.execute("UPDATE folders SET recovery_code = NULL, recovery = NULL WHERE owner = ?1", [&leser]).unwrap();
        drop(db);
        let s = reopen_as(&app, "leser", "start-kennwort-2");
        s.db().change_own_password(&crate::dbfile::file::Login { password: "start-kennwort-2".into(), ..Default::default() }, "leser-neu-2").unwrap();
        app.db = Box::new(s);
        app.reload_all();
        assert!(matches!(app.db.file().unwrap().personal_state(), PersonalState::Locked { recoverable: false, .. }));
        let items = click_on(&mut app, t("Sicherheit", "Security"), egui::PointerButton::Primary);
        assert_eq!(item_disabled(&items, p::label_restore()), None, "{items:?}");
        assert_eq!(item_disabled(&items, p::label_discard()), Some(false));
        esc(&mut app);
        let items = dialog_items(&mut app, p::open_restore);
        assert!(items.iter().any(|(l, _, _)| l == p::nothing_left()), "{items:?}");
        assert_eq!(item_disabled(&items, p::restore_button()), None);
        click_on(&mut app, p::discard_button(), egui::PointerButton::Primary);
        assert!(app.db.file().unwrap().personal_state() != PersonalState::None, "erst nach der Rückfrage");
        let items = settled(&mut app);
        assert!(items.iter().any(|(l, _, _)| l.contains(p::discard_loss())), "Rückfrage nennt den Verlust: {items:?}");
        click_on(&mut app, p::discard_final(), egui::PointerButton::Primary);
        assert_eq!(app.db.file().unwrap().personal_state(), PersonalState::None);
        app.dialogs.clear();
        app.new_dialogs.clear();
        let items = click_on(&mut app, t("Sicherheit", "Security"), egui::PointerButton::Primary);
        assert_eq!(item_disabled(&items, p::label_create()), Some(false), "neu anlegen geht: {items:?}");
    }

    // ---- Datenbankschlüssel erneuern: Menü und Angebot -------------------------------------

    /// Wie oft steht "Datenbankschlüssel erneuert" im Protokoll?
    fn rekey_audit_count(app: &App) -> i64 {
        rusqlite::Connection::open(app.db.file().unwrap().path()).unwrap().query_row("SELECT COUNT(*) FROM audit WHERE action = 'Datenbankschlüssel erneuert'", [], |r| r.get(0)).unwrap()
    }

    fn users_dlg(app: &mut App) -> &mut crate::dialogs::users::UsersDlg {
        app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<crate::dialogs::users::UsersDlg>())).expect("Benutzerverwaltung offen")
    }

    /// Konto im offenen Dialog "Benutzerverwaltung" auswählen, sperren und speichern.
    /// Dialog höher als das Bild: ans Ende rollen, wie mit dem Mausrad.
    fn scroll_down(app: &mut App) {
        ui_frame(app, vec![egui::Event::PointerMoved(egui::pos2(600.0, 400.0))]);
        ui_frame(app, vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -3000.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::NONE }]);
        for _ in 0..60 {
            ui_frame(app, Vec::new());
        }
    }

    fn deactivate_in_dialog(app: &mut App, name: &str) -> Vec<(String, bool, egui::Rect)> {
        let id = app.db.file().unwrap().users().into_iter().find(|u| u.username == name).unwrap().id;
        let d = users_dlg(app);
        d.select(&id);
        d.e_state = crate::dbfile::file::AccountState::Blocked;
        scroll_down(app);
        click_on(app, t("Anwenden", "Apply"), egui::PointerButton::Primary)
    }

    fn offer_line(name: &str, what: &str) -> String {
        match what {
            "gesperrt" => tf("Konto {} ist gesperrt.", "Account {} is blocked.", &[name]),
            _ => tf("Konto {} ist entfernt.", "Account {} is removed.", &[name]),
        }
    }

    /// Sicherheit > "Datenbankschlüssel erneuern…" zeigt den Text, "Jetzt erneuern" meldet die Zahlen
    /// des Berichts und schreibt genau einen Protokolleintrag.
    #[test]
    fn rekey_db_from_menu() {
        let (_g, mut app) = demo_app(None);
        let active = app.db.file().unwrap().users().iter().filter(|u| u.state == crate::dbfile::file::AccountState::Active).count();
        assert_eq!(rekey_audit_count(&app), 0);
        click_on(&mut app, t("Sicherheit", "Security"), egui::PointerButton::Primary);
        let items = click_on(&mut app, t("Datenbankschlüssel erneuern…", "Renew database key…"), egui::PointerButton::Primary);
        assert!(items.iter().any(|(l, _, _)| *l == crate::dialogs::rekey_db::confirm_text()), "Text der Rückfrage: {items:?}");
        let items = click_on(&mut app, t("Jetzt erneuern", "Renew now"), egui::PointerButton::Primary);
        let want = tf("an {} Konten zugestellt", "delivered to {} accounts", &[&active.to_string()]);
        assert!(items.iter().any(|(l, _, _)| l.starts_with(t("Neuer Datenbankschlüssel:", "New database key:")) && l.contains(&want)), "Meldung: {items:?}");
        assert_eq!(rekey_audit_count(&app), 1);
    }

    /// Nach dem Sperren steht das Angebot da. "Später" schreibt nichts, "Jetzt erneuern" erneuert.
    #[test]
    fn rekey_db_offered_after_deactivate() {
        let (_g, mut app) = demo_app(None);
        dialog_items(&mut app, crate::dialogs::users::open_users);
        let items = deactivate_in_dialog(&mut app, "leser");
        assert!(items.iter().any(|(l, _, _)| *l == offer_line("leser", "gesperrt")), "Angebot: {items:?}");
        assert!(items.iter().any(|(l, _, _)| *l == crate::dialogs::rekey_db::confirm_text()), "Text im Angebot: {items:?}");
        let items = click_on(&mut app, t("Später", "Later"), egui::PointerButton::Primary);
        assert!(!items.iter().any(|(l, _, _)| *l == offer_line("leser", "gesperrt")), "Angebot weg: {items:?}");
        assert_eq!(rekey_audit_count(&app), 0, "Später schreibt nichts");
        let items = deactivate_in_dialog(&mut app, "bearbeiter");
        assert!(items.iter().any(|(l, _, _)| *l == offer_line("bearbeiter", "gesperrt")), "{items:?}");
        let items = click_on(&mut app, t("Jetzt erneuern", "Renew now"), egui::PointerButton::Primary);
        assert_eq!(rekey_audit_count(&app), 1);
        assert!(!items.iter().any(|(l, _, _)| *l == offer_line("bearbeiter", "gesperrt")), "Angebot weg: {items:?}");
        assert!(items.iter().any(|(l, _, _)| l.starts_with(t("Neuer Datenbankschlüssel:", "New database key:"))), "Ergebnis im selben Fenster: {items:?}");
    }

    /// Letzte Anmeldung: Spalte nur bei einer Datenbank am Server, ohne Eintrag "nicht erfasst".
    #[test]
    fn users_show_last_login() {
        use crate::dialogs::users::{demo_users_logins, open_users, Logins};
        let (_g, mut app) = demo_app(None);
        let head = t("Letzte Anmeldung", "Last sign-in");
        let has = |items: &[(String, bool, egui::Rect)], l: &str| items.iter().any(|(i, _, _)| i == l);
        assert!(!has(&dialog_items(&mut app, open_users), head), "Datei ohne Server");
        let items = dialog_items(&mut app, demo_users_logins);
        let today = chrono::Local::now().format("%d.%m.%Y").to_string();
        let near = (chrono::Local::now() - chrono::Duration::seconds(400)).format("%d.%m.%Y").to_string();
        assert!(has(&items, head) && has(&items, t("nicht erfasst", "not recorded")), "{items:?}");
        assert!(items.iter().any(|(l, _, _)| l.starts_with(&today) || l.starts_with(&near)), "{items:?}");
        // Älterer Server: ein Strich, kein "nicht erfasst"
        users_dlg(&mut app).logins = Logins::Known(None);
        for _ in 0..2 {
            ui_frame(&mut app, Vec::new());
        }
        let items = ui_frame(&mut app, Vec::new());
        assert!(has(&items, "-") && !has(&items, t("nicht erfasst", "not recorded")), "{items:?}");
    }

    /// Klick im Baum zeigt das Konto, geänderte Felder fragen vor dem Wechsel nach: Abbrechen bleibt, Verwerfen
    /// wechselt ohne, Speichern mit den Änderungen. Solange etwas offen ist, ruht, was sofort gälte.
    #[test]
    fn users_ask_before_leaving() {
        let (_g, mut app) = demo_app(None);
        let left = egui::PointerButton::Primary;
        let name = |app: &App, n: &str| app.db.file().unwrap().users().into_iter().find(|u| u.username == n).unwrap().display_name;
        let has = |items: &[(String, bool, egui::Rect)], l: &str| items.iter().any(|(i, _, _)| i == l);
        let ask = t("Änderungen speichern?", "Save changes?");
        let items = dialog_items(&mut app, crate::dialogs::users::open_users);
        assert!(has(&items, t("Rollen", "Roles")), "Übersicht zuerst: {items:?}");
        let reset = t("Kennwort zurücksetzen…", "Reset password…");
        let items = click_on(&mut app, "leser", left);
        assert_eq!((item_disabled(&items, reset), item_disabled(&items, t("Anwenden", "Apply"))), (Some(false), Some(true)), "{items:?}");
        users_dlg(&mut app).e_display = "Leser Neu".into();
        let items = settled(&mut app);
        assert_eq!((item_disabled(&items, reset), item_disabled(&items, t("Anwenden", "Apply"))), (Some(true), Some(false)), "{items:?}");
        assert!(has(&click_on(&mut app, "bearbeiter", left), ask));
        // Das der Rückfrage, "Abbrechen" darunter schlösse das Fenster
        click_beside(&mut app, t("Abbrechen", "Cancel"), t("Verwerfen", "Discard"));
        settled(&mut app);
        assert_eq!(users_dlg(&mut app).e_display, "Leser Neu", "bleibt");
        click_on(&mut app, "bearbeiter", left);
        click_on(&mut app, t("Verwerfen", "Discard"), left);
        settled(&mut app);
        assert_eq!(users_dlg(&mut app).e_display.clone(), name(&app, "bearbeiter"));
        assert_ne!(name(&app, "leser"), "Leser Neu");
        users_dlg(&mut app).e_display = "Bea".into();
        settled(&mut app);
        click_on(&mut app, "leser", left);
        click_on(&mut app, t("Speichern", "Save"), left);
        settled(&mut app);
        assert_eq!((name(&app, "bearbeiter"), users_dlg(&mut app).e_display.clone()), ("Bea".into(), name(&app, "leser")));
        // OK ohne Änderungen schließt
        click_on(&mut app, "OK", left);
        settled(&mut app);
        assert!(app.dialogs.is_empty());
    }

    /// "Neu" nimmt die Rolle aus dem Baum, ohne Namen lässt sich nichts anlegen. Danach bleibt das Fenster offen, zeigt
    /// das neue Konto und das Startkennwort auch noch, wenn man ein anderes Konto ansieht.
    #[test]
    fn new_user_keeps_password_visible() {
        let (_g, mut app) = demo_app(None);
        let left = egui::PointerButton::Primary;
        let (new, create) = (t("Neu", "New"), t("Anlegen", "Create"));
        dialog_items(&mut app, crate::dialogs::users::open_users);
        click_on(&mut app, new, left);
        assert_eq!(users_dlg(&mut app).n_role, crate::dbfile::file::Role::Reader, "Vorgabe Leser");
        // Nichts eingegeben: keine Rückfrage
        click_on(&mut app, t("Administratoren", "Administrators"), left);
        let items = click_on(&mut app, new, left);
        assert_eq!(users_dlg(&mut app).n_role, crate::dbfile::file::Role::Admin);
        assert_eq!(item_disabled(&items, create), Some(true));
        let d = users_dlg(&mut app);
        d.n_user = "zweiter".into();
        d.n_role = crate::dbfile::file::Role::Editor;
        let pw = d.n_pw.clone();
        settled(&mut app);
        let items = click_on(&mut app, create, left);
        assert!(items.iter().any(|(l, _, _)| l.contains(&pw)), "{items:?}");
        assert!(items.iter().any(|(l, _, _)| l.starts_with("zweiter, ")), "im Baum mit Zusatz: {items:?}");
        let id = app.db.file().unwrap().users().into_iter().find(|u| u.username == "zweiter").unwrap().id;
        assert_eq!(users_dlg(&mut app).sel, Some(id));
        let items = click_on(&mut app, "leser", left);
        assert!(items.iter().any(|(l, _, _)| l.contains(&pw)), "noch da: {items:?}");
        // Die nächste Aktion löst die Meldung ab
        users_dlg(&mut app).e_display = "L".into();
        settled(&mut app);
        let items = click_on(&mut app, t("Anwenden", "Apply"), left);
        assert!(!items.iter().any(|(l, _, _)| l.contains(&pw)), "{items:?}");
    }

    /// OK nach dem Sperren schließt nicht, solange das Angebot zum Erneuern unbeantwortet ist, und das Erneuern lässt
    /// inzwischen geänderte Felder stehen.
    #[test]
    fn ok_keeps_the_offer_open() {
        let (_g, mut app) = demo_app(None);
        let left = egui::PointerButton::Primary;
        dialog_items(&mut app, crate::dialogs::users::open_users);
        let id = app.db.file().unwrap().users().into_iter().find(|u| u.username == "leser").unwrap().id;
        let d = users_dlg(&mut app);
        d.select(&id);
        d.e_state = crate::dbfile::file::AccountState::Blocked;
        settled(&mut app);
        let items = click_on(&mut app, "OK", left);
        assert!(items.iter().any(|(l, _, _)| *l == offer_line("leser", "gesperrt")), "{items:?}");
        users_dlg(&mut app).e_display = "Geändert".into();
        settled(&mut app);
        click_on(&mut app, t("Jetzt erneuern", "Renew now"), left);
        assert_eq!((rekey_audit_count(&app), users_dlg(&mut app).e_display.as_str()), (1, "Geändert"));
    }

    /// OTP eines Kontos fällt erst nach der Rückfrage weg.
    #[test]
    fn reset_otp_asks_first() {
        let (_g, mut app) = demo_app(None);
        let left = egui::PointerButton::Primary;
        let secret = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
        let s = reopen_as(&app, "leser", DEMO_USER_PASSWORD);
        let ok = s.db().set_own_otp(&crate::dbfile::file::Login { password: DEMO_USER_PASSWORD.into(), ..Default::default() }, Some(secret), None);
        drop(s);
        ok.unwrap();
        let otp = |app: &App| app.db.file().unwrap().users().into_iter().find(|u| u.username == "leser").unwrap().otp;
        assert!(otp(&app));
        dialog_items(&mut app, crate::dialogs::users::open_users);
        click_on(&mut app, "leser", left);
        click_on(&mut app, t("OTP zurücksetzen…", "Reset OTP…"), left);
        assert!(otp(&app), "erst die Rückfrage");
        click_on(&mut app, t("Zurücksetzen", "Reset"), left);
        assert!(!otp(&app));
    }

    /// Pausieren und wieder Aktivieren: Hinweis vor dem Speichern, kein Angebot zum Erneuern, kein
    /// Entfernen, die Freigaben bleiben.
    #[test]
    fn pause_and_resume_account() {
        use crate::dbfile::file::AccountState::{Active, Blocked, Paused};
        let (_g, mut app) = demo_app(None);
        let grants = |app: &App| -> i64 { rusqlite::Connection::open(app.db.file().unwrap().path()).unwrap().query_row("SELECT COUNT(*) FROM group_access", [], |r| r.get(0)).unwrap() };
        let before = grants(&app);
        dialog_items(&mut app, crate::dialogs::users::open_users);
        let id = app.db.file().unwrap().users().into_iter().find(|u| u.username == "bearbeiter").unwrap().id;
        let state = |app: &App| app.db.file().unwrap().users().into_iter().find(|u| u.id == id).unwrap().state;
        let hint = |o, n| crate::dialogs::users::state_hint(crate::dbfile::file::Role::Editor, o, n).unwrap();
        let save = t("Anwenden", "Apply");
        let d = users_dlg(&mut app);
        d.select(&id);
        d.e_state = Paused;
        ui_frame(&mut app, Vec::new());
        let items = ui_frame(&mut app, Vec::new());
        assert!(items.iter().any(|(l, _, _)| *l == hint(Active, Paused)), "Hinweis: {items:?}");
        let items = click_on(&mut app, save, egui::PointerButton::Primary);
        assert_eq!(state(&app), Paused);
        assert!(users_dlg(&mut app).offer.is_none() && users_dlg(&mut app).error.is_none());
        assert!(!items.iter().any(|(l, _, _)| *l == hint(Active, Paused) || l == t("Konto entfernen…", "Remove account…")), "{items:?}");
        assert_eq!(grants(&app), before, "Freigaben bleiben");
        users_dlg(&mut app).e_state = Active;
        click_on(&mut app, save, egui::PointerButton::Primary);
        assert_eq!((state(&app), grants(&app)), (Active, before));
        assert_eq!(rekey_audit_count(&app), 0);
        // Sperren sagt vorher, was es kostet, und bietet danach das Erneuern an
        users_dlg(&mut app).e_state = Blocked;
        ui_frame(&mut app, Vec::new());
        let items = ui_frame(&mut app, Vec::new());
        assert!(items.iter().any(|(l, _, _)| *l == hint(Active, Blocked)), "{items:?}");
        let items = click_on(&mut app, save, egui::PointerButton::Primary);
        assert!(items.iter().any(|(l, _, _)| *l == crate::dialogs::users::later_hint()), "{items:?}");
        assert!(grants(&app) < before);
    }

    /// Wird das Konto wieder aktiviert, ohne zu erneuern, verschwindet das Angebot.
    #[test]
    fn rekey_db_offer_cleared_on_reactivate() {
        let (_g, mut app) = demo_app(None);
        dialog_items(&mut app, crate::dialogs::users::open_users);
        let items = deactivate_in_dialog(&mut app, "leser");
        assert!(items.iter().any(|(l, _, _)| *l == offer_line("leser", "gesperrt")), "Angebot: {items:?}");
        users_dlg(&mut app).e_state = crate::dbfile::file::AccountState::Active;
        scroll_down(&mut app);
        let items = click_on(&mut app, t("Anwenden", "Apply"), egui::PointerButton::Primary);
        assert!(!items.iter().any(|(l, _, _)| *l == offer_line("leser", "gesperrt")), "Angebot weg: {items:?}");
        assert_eq!(rekey_audit_count(&app), 0);
    }

    /// "Persönlichen Bereich übernehmen…" steht neben "Konto entfernen…" nur bei gesperrten
    /// Konten mit Bereich: nicht beim aktiven `leser`, nicht beim gesperrten `bearbeiter` (kein
    /// Bereich), wohl beim gesperrten `leser`.
    #[test]
    fn takeover_button_only_for_deactivated_with_area() {
        let (_g, mut app) = demo_app(None);
        let label = t("Persönlichen Bereich übernehmen…", "Take over personal area…");
        let remove = t("Konto entfernen…", "Remove account…");
        dialog_items(&mut app, crate::dialogs::users::open_users);
        let leser = app.db.file().unwrap().users().into_iter().find(|u| u.username == "leser").unwrap().id;
        users_dlg(&mut app).select(&leser);
        let items = settled(&mut app);
        assert_eq!(item_disabled(&items, label), None, "aktiv: {items:?}");
        let items = deactivate_in_dialog(&mut app, "bearbeiter");
        assert_eq!(item_disabled(&items, remove), Some(false), "gesperrt: {items:?}");
        assert_eq!(item_disabled(&items, label), None, "ohne Bereich: {items:?}");
        let items = deactivate_in_dialog(&mut app, "leser");
        assert_eq!(item_disabled(&items, remove), Some(false), "{items:?}");
        assert_eq!(item_disabled(&items, label), Some(false), "gesperrt mit Bereich: {items:?}");
    }

    /// "Persönlichen Bereich übernehmen…" öffnet keine Dateiauswahl: ohne Notfallschlüssel kommt
    /// der Hinweis darauf, mit ihm erst die Rückfrage ("Übernehmen…" links, "Abbrechen" rechts).
    /// "Übernehmen…" wird nicht geklickt, das öffnete die Dateiauswahl.
    #[test]
    fn takeover_asks_first() {
        use crate::dialogs::users::{no_escrow_text, takeover_confirm_text};
        let (_g, mut app) = demo_app(None);
        let label = t("Persönlichen Bereich übernehmen…", "Take over personal area…");
        let (go, cancel) = (t("Übernehmen…", "Take over…"), t("Abbrechen", "Cancel"));
        dialog_items(&mut app, crate::dialogs::users::open_users);
        let items = deactivate_in_dialog(&mut app, "leser");
        // Mit dem Angebot zum Erneuern höher als der Bildschirm: Titel und Fußzeile bleiben erreichbar
        let win = items.iter().find(|(l, _, _)| l == t("Benutzerverwaltung", "User management")).unwrap().2;
        assert!(win.top() >= 0.0 && win.bottom() <= 800.0, "Fenster im Bildschirm: {win:?}");
        click_on(&mut app, t("Später", "Later"), egui::PointerButton::Primary);
        // Ohne Notfallschlüssel: der Hinweis, keine Rückfrage
        let items = click_on(&mut app, label, egui::PointerButton::Primary);
        assert!(items.iter().any(|(l, _, _)| l == no_escrow_text()), "Hinweis: {items:?}");
        assert_eq!(item_disabled(&items, go), None, "{items:?}");
        assert!(users_dlg(&mut app).confirm_takeover.is_none());
        // Mit Notfallschlüssel: die Rückfrage
        app.db.file().unwrap().set_escrow(&crate::dbfile::escrow::new_escrow_file(), None).unwrap();
        let items = click_on(&mut app, label, egui::PointerButton::Primary);
        assert!(items.iter().any(|(l, _, _)| *l == takeover_confirm_text("leser")), "Rückfrage: {items:?}");
        assert!(!items.iter().any(|(l, _, _)| l == no_escrow_text()), "Hinweis weg: {items:?}");
        assert_eq!(item_disabled(&items, label), None, "Knopf weg, solange die Rückfrage offen ist: {items:?}");
        let go_at = items.iter().find(|(l, _, _)| l == go).unwrap_or_else(|| panic!("{go}: {items:?}")).2.center();
        assert!(items.iter().any(|(l, _, r)| l == cancel && (r.center().y - go_at.y).abs() < 4.0 && r.center().x > go_at.x), "Übernehmen links, Abbrechen rechts: {items:?}");
        // Abbrechen: Rückfrage weg, nichts übernommen
        let items = click_beside(&mut app, cancel, go);
        assert!(!items.iter().any(|(l, _, _)| *l == takeover_confirm_text("leser")), "{items:?}");
        assert_eq!(item_disabled(&items, label), Some(false), "{items:?}");
        assert!(app.db.file().unwrap().users().iter().find(|u| u.username == "leser").unwrap().has_area);
    }

    /// Notfallschlüssel aus dem Dialog: die Datei entsteht nur neu (nie über eine vorhandene),
    /// scheitert das Eintragen, ist sie wieder weg; Wechseln mit der bisherigen Datei. Danach
    /// übernimmt "Benutzerverwaltung" den Bereich des gesperrten `leser` mit der Datei.
    #[test]
    fn escrow_dialog_files_and_takeover() {
        use crate::dialogs::escrow::set_up_to;
        let (_g, mut app) = demo_app(None);
        let dir = test_dir();
        let (first, second, third) = (dir.join("a.rdpmkey"), dir.join("b.rdpmkey"), dir.join("c.rdpmkey"));
        let fp = |app: &App| app.db.file().unwrap().escrow_info().expect("eingerichtet").fingerprint;
        let msg = set_up_to(&mut app, &first, None).unwrap();
        let fp1 = fp(&app);
        assert!(msg.contains(&fp1) && msg.contains(&first.display().to_string()), "{msg}");
        let bytes = std::fs::read(&first).unwrap();
        assert!(crate::dbfile::escrow::parse_escrow_file(&bytes).is_ok());
        // Vorhandene Datei: nichts überschrieben, nichts eingetragen
        assert!(set_up_to(&mut app, &first, None).is_err());
        assert_eq!(std::fs::read(&first).unwrap(), bytes, "nicht überschrieben");
        // Schon eingerichtet, ohne bisherige Datei: abgelehnt, die neue Datei ist wieder weg
        assert!(set_up_to(&mut app, &second, None).is_err());
        assert!(!second.exists(), "nach dem Fehler gelöscht");
        assert_eq!(fp(&app), fp1);
        // Wechseln mit der bisherigen Datei
        set_up_to(&mut app, &third, Some(&bytes)).unwrap();
        assert_ne!(fp(&app), fp1);
        // leser holt das Hinterlegen nach, dann gesperrt und mit der neuen Datei übernommen
        let s = reopen_as(&app, "leser", DEMO_USER_PASSWORD);
        assert!(s.db().catch_up_escrow().unwrap(), "hinterlegt");
        drop(s);
        let mut d = crate::dialogs::users::UsersDlg::new(&app);
        let leser = d.users.iter().find(|u| u.username == "leser").unwrap().id.clone();
        d.select(&leser);
        d.e_state = crate::dbfile::file::AccountState::Blocked;
        d.save(&mut app);
        d.take_over(&mut app, &third);
        assert!(d.error.is_none(), "{:?}", d.error);
        assert!(!d.users.iter().find(|u| u.username == "leser").unwrap().has_area, "kein Bereich mehr");
        assert!(app.status.contains(t("übernommen", "taken over")), "{}", app.status);
        assert!(app.folders.iter().any(|f| f.name.starts_with(t("Übernommen: ", "Taken over: "))), "Ordner im Baum");
    }

    // ---- Superadmin --------------------------------------------------------------------

    /// Demo mit Notfallschlüssel (Datei nur im Speicher) und aktiviertem Superadmin; liefert seine ID.
    fn demo_superadmin(app: &mut App) -> String {
        let escrow = crate::dbfile::escrow::new_escrow_file();
        let ops = app.db.file().unwrap();
        ops.set_escrow(&escrow, None).unwrap();
        ops.activate_superadmin(&escrow, "superadmin-kennwort-1", &[7u8; 32]).unwrap();
        app.reload_all();
        app.db.file().unwrap().users().into_iter().find(|u| u.username == "superadmin").unwrap().id
    }

    /// Benutzerverwaltung mit ausgewähltem Superadmin: Anzeigename, Rolle, Aktiv, Pflicht,
    /// "Anwenden" und "Kennwort zurücksetzen" ausgegraut, "Konto entfernen…" und "OTP
    /// zurücksetzen" nicht da, dafür der Hinweis. Ein anderes Konto bleibt bedienbar.
    #[test]
    fn superadmin_row_locked() {
        let (_g, mut app) = demo_app(None);
        let id = demo_superadmin(&mut app);
        let hint = crate::dialogs::users::superadmin_hint();
        dialog_items(&mut app, crate::dialogs::users::open_users);
        users_dlg(&mut app).select(&id);
        let items = settled(&mut app);
        assert!(items.iter().any(|(l, _, _)| l == hint), "Hinweis: {items:?}");
        let of = |label: &str| -> Vec<bool> { items.iter().filter(|(l, _, _)| l == label).map(|(_, d, _)| *d).collect() };
        for label in [t("Anwenden", "Apply"), t("Kennwort zurücksetzen…", "Reset password…"), "OTP", t("Schlüsseldatei", "Key file")] {
            let found = of(label);
            assert!(!found.is_empty() && found.iter().all(|d| *d), "{label} ausgegraut: {found:?} {items:?}");
        }
        // "Schlüsseldatei" steht beim Superadmin fest angehakt
        let boxes: Vec<_> = ui_toggled(&mut app, t("Schlüsseldatei", "Key file")).into_iter().filter(|(c, _)| c.is_some()).collect();
        assert!(!boxes.is_empty() && boxes.iter().all(|(c, _)| *c == Some(true)), "Schlüsseldatei angehakt: {boxes:?}");
        assert!(of("Superadmin").iter().any(|d| *d), "Anzeigename gesperrt: {items:?}");
        assert!(of(crate::dbfile::file::Role::Admin.label()).iter().any(|d| *d), "Rolle gesperrt: {items:?}");
        assert_eq!(item_disabled(&items, t("Ausscheiden", "Leaving")), None);
        assert_eq!(item_disabled(&items, t("Konto entfernen…", "Remove account…")), None);
        assert_eq!(item_disabled(&items, t("OTP zurücksetzen…", "Reset OTP…")), None);
        // Ein anderes Konto: bedienbar, ohne Hinweis
        let leser = app.db.file().unwrap().users().into_iter().find(|u| u.username == "leser").unwrap().id;
        users_dlg(&mut app).select(&leser);
        let items = settled(&mut app);
        assert!(!items.iter().any(|(l, _, _)| l == hint), "{items:?}");
        assert_eq!(item_disabled(&items, t("Anwenden", "Apply")), Some(true), "nichts geändert");
        // Auch in der Toolbar steht ein "OTP", hier ausgegraut: es zählt die Pflicht im Fenster
        assert!(items.iter().any(|(l, d, _)| l == "OTP" && !d), "Pflicht OTP bedienbar: {items:?}");
        assert_eq!(item_disabled(&items, t("Kennwort zurücksetzen…", "Reset password…")), Some(false));
    }

    /// Superadmin aktivieren und neu einrichten über die Dialogfunktion, ohne Dateidialog:
    /// ungleiche Kennwörter schreiben nichts, eine vorhandene Schlüsseldatei wird nie überschrieben,
    /// scheitert das Aktivieren, ist die neue Datei wieder weg. Danach gibt es Konto und Datei, die
    /// Anmeldung klappt mit beiden; neu einrichten macht die alte Datei wertlos.
    #[test]
    fn superadmin_dialog_steps() {
        use crate::dialogs::superadmin::{password_mismatch, SuperadminDlg};
        let (_g, mut app) = demo_app(None);
        let dir = test_dir();
        let escrow = dir.join("notfall.rdpmkey");
        let bytes = crate::dbfile::escrow::new_escrow_file();
        std::fs::write(&escrow, &bytes).unwrap();
        let other = dir.join("fremd.rdpmkey");
        std::fs::write(&other, crate::dbfile::escrow::new_escrow_file()).unwrap();
        app.db.file().unwrap().set_escrow(&bytes, None).unwrap();
        app.reload_all();
        let key = dir.join("superadmin.key");
        let has_account = |app: &App| app.db.file().unwrap().users().iter().any(|u| u.username == "superadmin");
        let head = |app: &App| -> i64 { rusqlite::Connection::open(app.db.file().unwrap().path()).unwrap().query_row("SELECT COUNT(*) FROM audit", [], |r| r.get(0)).unwrap() };
        let before = head(&app);
        let mut d = SuperadminDlg::new(&app);
        assert!(!d.reset);
        d.escrow_path = Some(escrow.clone());
        d.keyfile_path = Some(key.clone());
        // Kennwörter ungleich: Meldung, nichts geschrieben
        d.pw1 = "superadmin-kennwort-1".into();
        d.pw2 = "superadmin-kennwort-2".into();
        d.submit(&mut app);
        assert_eq!(d.error.as_deref(), Some(password_mismatch()));
        assert!(!key.exists() && !has_account(&app));
        assert_eq!(head(&app), before);
        // Schlüsseldatei-Ziel vorhanden: nicht überschrieben
        d.pw2 = d.pw1.clone();
        std::fs::write(&key, b"vorher").unwrap();
        d.submit(&mut app);
        assert!(d.error.as_deref().is_some_and(|e| e.contains(&key.display().to_string())), "{:?}", d.error);
        assert_eq!(std::fs::read(&key).unwrap(), b"vorher", "nicht überschrieben");
        assert!(!has_account(&app));
        std::fs::remove_file(&key).unwrap();
        // Fremde Notfalldatei, zu kurzes Kennwort: abgelehnt, die neue Datei ist wieder weg
        d.escrow_path = Some(other.clone());
        d.submit(&mut app);
        assert!(d.error.is_some() && !key.exists() && !has_account(&app), "{:?}", d.error);
        d.escrow_path = Some(escrow.clone());
        d.pw1 = "kurz".into();
        d.pw2 = "kurz".into();
        d.submit(&mut app);
        assert!(d.error.is_some() && !key.exists() && !has_account(&app), "{:?}", d.error);
        assert_eq!(head(&app), before);
        // Erfolg: Konto da, Datei da, der Hinweis nennt sie
        d.pw1 = "superadmin-kennwort-1".into();
        d.pw2 = d.pw1.clone();
        d.submit(&mut app);
        assert!(d.error.is_none(), "{:?}", d.error);
        assert!(d.done.as_deref().is_some_and(|m| m.contains(&key.display().to_string())), "{:?}", d.done);
        assert!(key.exists() && has_account(&app));
        assert!(app.superadmin.as_ref().is_some_and(|i| i.valid && i.gen == 1), "Menü-Stand nachgezogen");
        let file = app.demo.as_ref().unwrap().file.clone();
        let login = |pw: &str, k: &std::path::Path| crate::dbfile::file::Login { password: pw.into(), keyfile: Some(crate::dbfile::file::keyfile_hash(k).unwrap()), ..Default::default() };
        assert!(crate::dbfile::file::DbFile::open(&file, "superadmin", &login("superadmin-kennwort-1", &key)).is_ok());
        // Neu einrichten: derselbe Dialog, neue Datei, die alte gilt nicht mehr
        let mut d = SuperadminDlg::new(&app);
        assert!(d.reset);
        let key2 = dir.join("superadmin-2.key");
        d.escrow_path = Some(escrow.clone());
        d.keyfile_path = Some(key2.clone());
        d.pw1 = "superadmin-kennwort-3".into();
        d.pw2 = d.pw1.clone();
        d.submit(&mut app);
        assert!(d.error.is_none(), "{:?}", d.error);
        assert!(key2.exists());
        assert_eq!(app.superadmin.as_ref().map(|i| i.gen), Some(2));
        assert!(crate::dbfile::file::DbFile::open(&file, "superadmin", &login("superadmin-kennwort-1", &key)).is_err());
        assert!(crate::dbfile::file::DbFile::open(&file, "superadmin", &login("superadmin-kennwort-3", &key2)).is_ok());
    }

    /// Rechte am Ordner: die Zeile des Superadmin ist angehakt und gesperrt, mit eigenem Hinweis;
    /// abgewählt bleibt er trotzdem unter den Mitgliedern.
    #[test]
    fn access_dialog_keeps_superadmin() {
        let (_g, mut app) = demo_app(None);
        let id = demo_superadmin(&mut app);
        dialog_items(&mut app, crate::dialogs::access::demo);
        let folder = app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<crate::dialogs::access::AccessDlg>())).expect("Rechte offen").folder_id.clone();
        assert!(app.is_protected(&folder), "geschützter Ordner der Demo");
        let mut d = crate::dialogs::access::AccessDlg::new(&app, &folder);
        let row = d.rows.iter().find(|r| r.id == id).cloned().expect("Zeile Superadmin");
        assert!(row.has);
        assert_eq!(d.lock_hint(&row), Some(crate::dbfile::superadmin::superadmin_in_folders()));
        let other = d.rows.iter().find(|r| r.username == "admin").cloned().unwrap();
        assert_eq!(d.lock_hint(&other), Some(t("Administratoren haben immer Zugriff.", "Administrators always have access.").to_string()));
        let leser = d.rows.iter().find(|r| r.role != crate::dbfile::file::Role::Admin).cloned().unwrap();
        assert_eq!(d.lock_hint(&leser), None);
        d.rows.iter_mut().find(|r| r.id == id).unwrap().has = false;
        assert!(d.members().iter().any(|m| m.0 == id));
        assert!(d.save(&mut app), "speichern geht");
        assert!(app.db.file().unwrap().folder_access(&folder).unwrap().members.iter().any(|m| m.0 == id));
    }

    /// Nach dem Entfernen nur dann ein Angebot, wenn das Konto den Schlüssel noch hatte.
    #[test]
    fn rekey_db_offered_after_remove_only_if_needed() {
        let (_g, mut app) = demo_app(None);
        let remove = |app: &mut App, name: &str| {
            let id = app.db.file().unwrap().users().into_iter().find(|u| u.username == name).unwrap().id;
            users_dlg(app).select(&id);
            click_on(app, t("Konto entfernen…", "Remove account…"), egui::PointerButton::Primary);
            let items = click_on(app, t("Endgültig entfernen", "Remove permanently"), egui::PointerButton::Primary);
            if items.iter().any(|(l, _, _)| l == t("Ja, verwerfen", "Yes, discard")) {
                return click_on(app, t("Ja, verwerfen", "Yes, discard"), egui::PointerButton::Primary);
            }
            items
        };
        dialog_items(&mut app, crate::dialogs::users::open_users);
        // Gesperrt und erneuert: das Konto ist schon ausgesperrt, nichts mehr anzubieten
        deactivate_in_dialog(&mut app, "leser");
        click_on(&mut app, t("Jetzt erneuern", "Renew now"), egui::PointerButton::Primary);
        assert_eq!(rekey_audit_count(&app), 1);
        let items = remove(&mut app, "leser");
        assert!(!app.db.file().unwrap().users().iter().any(|u| u.username == "leser"), "entfernt");
        assert!(!items.iter().any(|(l, _, _)| *l == offer_line("leser", "entfernt")), "kein Angebot: {items:?}");
        // Gesperrt ohne Erneuern (am Speicher vorbei an der Oberfläche): das Entfernen bietet es an
        let b = app.db.file().unwrap().users().into_iter().find(|u| u.username == "bearbeiter").unwrap();
        app.db.file().unwrap().update_user(&b.id, &b.display_name, b.role, crate::dbfile::file::AccountState::Blocked, b.required).unwrap();
        users_dlg(&mut app).users = app.db.file().unwrap().users();
        let items = remove(&mut app, "bearbeiter");
        assert!(items.iter().any(|(l, _, _)| *l == offer_line("bearbeiter", "entfernt")), "Angebot: {items:?}");
        assert_eq!(rekey_audit_count(&app), 1, "das Angebot allein schreibt nichts");
    }
    /// Entfernen eines Kontos mit Bereich fragt, ob er verworfen wird. "Nein" lässt Konto und
    /// Bereich stehen (mit dem Grund), "Ja" entfernt beides.
    #[test]
    fn remove_user_asks_to_discard() {
        use crate::dbfile::file::{Required, Role};
        let (_g, mut app) = demo_app(None);
        let ops = app.db.file().unwrap();
        let leser = ops.users().into_iter().find(|u| u.username == "leser").unwrap();
        assert!(leser.has_area, "Demo: Leser hat einen Bereich");
        ops.update_user(&leser.id, &leser.display_name, Role::Reader, crate::dbfile::file::AccountState::Blocked, Required::default()).unwrap();
        let users = |app: &App| app.db.file().unwrap().users();
        let pick = |app: &mut App| {
            app.dialogs.iter_mut().find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<crate::dialogs::users::UsersDlg>())).unwrap().select(&leser.id);
        };
        dialog_items(&mut app, crate::dialogs::users::open_users);
        pick(&mut app);
        click_on(&mut app, t("Konto entfernen…", "Remove account…"), egui::PointerButton::Primary);
        let items = click_on(&mut app, t("Endgültig entfernen", "Remove permanently"), egui::PointerButton::Primary);
        let ask = t("Persönlichen Bereich verwerfen?", "Discard personal area?");
        assert!(items.iter().any(|(l, _, _)| l == ask), "Rückfrage: {items:?}");
        assert!(users(&app).iter().any(|u| u.id == leser.id), "noch nichts entfernt");
        let items = click_on(&mut app, t("Nein", "No"), egui::PointerButton::Primary);
        let u = users(&app).into_iter().find(|u| u.id == leser.id).expect("Konto bleibt");
        assert!(u.has_area, "Bereich bleibt");
        assert!(!items.iter().any(|(l, _, _)| l.contains(t("Das Konto hat einen persönlichen Bereich.", "The account has a personal area."))), "kein Fehler: {items:?}");
        assert!(items.iter().any(|(l, _, _)| l == t("Konto entfernen…", "Remove account…")), "abgebrochen: {items:?}");
        assert!(app.status.contains("nicht entfernt") || app.status.contains("not removed"), "{}", app.status);
        // Der Speicher lehnt ohne Verwerfen weiter ab
        assert!(app.db.file().unwrap().remove_user(&leser.id, false).is_err());
        // Und mit Ja
        click_on(&mut app, t("Konto entfernen…", "Remove account…"), egui::PointerButton::Primary);
        click_on(&mut app, t("Endgültig entfernen", "Remove permanently"), egui::PointerButton::Primary);
        click_on(&mut app, t("Ja, verwerfen", "Yes, discard"), egui::PointerButton::Primary);
        assert!(!users(&app).iter().any(|u| u.id == leser.id), "entfernt");
        let left: i64 = rusqlite::Connection::open(&app.demo.as_ref().unwrap().file)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM folders WHERE owner = ?1", [&leser.id], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "Bereich verworfen");
    }

    /// Neue Schlüsseldatei mit offenem Bereich: der Bereich bekommt einen neuen Schlüssel und einen
    /// neuen Code, der Code-Dialog zeigt ihn (mit eigener Kopfzeile) und er steht bis zur
    /// Bestätigung in `pending_code`. Danach, wie mit gemerkter Anmeldung: ein neuer Code fragt
    /// erst nach Kennwort und Schlüsseldatei.
    #[test]
    fn keyfile_change_and_renew_show_code() {
        use crate::dbfile::file::{DbFile, Login};
        use crate::dialogs::personal as p;
        let (_g, mut app) = demo_app(Some("bearbeiter"));
        app.db.file().unwrap().create_personal_area().unwrap();
        app.reload_all();
        assert!(app.personal.is_some());
        let key = test_dir().join("bearbeiter-neu.key");
        crate::dbfile::file::create_keyfile(&key).unwrap();
        let hash = crate::dbfile::file::keyfile_hash(&key).unwrap();
        app.set_own_keyfile(DEMO_USER_PASSWORD, Some(&key)).expect("Schlüsseldatei eingerichtet");
        let kind = app.new_dialogs.iter_mut().find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<p::CodeDlg>()).map(|c| c.kind()));
        assert_eq!(kind, Some(p::CodeKind::Keyfile), "Code-Dialog nach dem Wechsel");
        assert!(app.pending_code.as_ref().is_some_and(|c| c.kind == p::CodeKind::Keyfile));
        app.new_dialogs.clear();
        app.pending_code = None;
        // Gemerkte Anmeldung: Schlüsseldatei unbekannt
        let demo = app.demo.as_ref().unwrap();
        let (_, kek) = DbFile::open(&demo.file, "bearbeiter", &Login { password: DEMO_USER_PASSWORD.into(), keyfile: Some(hash.clone()), ..Default::default() }).unwrap();
        let file = DbFile::open_with_kek(&demo.file, "bearbeiter", &kek).unwrap();
        let local = crate::dbfile::local::LocalState::open(&demo.dir, &file.db_id()).unwrap();
        app.db = Box::new(crate::dbfile::store::FileStore::new(file, local));
        app.reload_all();
        assert!(app.db.file().unwrap().needs_keyfile_confirm());
        p::renew_code(&mut app);
        settled(&mut app);
        click_on(&mut app, t("Ja", "Yes"), egui::PointerButton::Primary);
        settled(&mut app);
        let i = app.dialogs.iter_mut().position(|d| d.as_any().is_some_and(|a| a.is::<p::KeyfileConfirmDlg>())).expect("Rückfrage Kennwort und Schlüsseldatei");
        let mut boxed = app.dialogs.remove(i);
        let d = boxed.as_any().and_then(|a| a.downcast_mut::<p::KeyfileConfirmDlg>()).unwrap();
        assert_eq!(d.then, p::Then::Renew);
        d.path = key.display().to_string();
        d.password = DEMO_USER_PASSWORD.into();
        assert!(!d.submit(&mut app), "{:?}", d.error);
        let kind = app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<p::CodeDlg>()).map(|c| c.kind()));
        assert_eq!(kind, Some(p::CodeKind::Renewed), "neuer Code nach der Bestätigung");
        app.dialogs.clear();
        app.new_dialogs.clear();
        app.pending_code = None;
        // Schlüsseldatei entfernen: eigener Text, der Code ist dann der einzige Weg zurück
        app.set_own_keyfile(DEMO_USER_PASSWORD, None).expect("Schlüsseldatei entfernt");
        let kind = app.new_dialogs.iter_mut().find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<p::CodeDlg>()).map(|c| c.kind()));
        assert_eq!(kind, Some(p::CodeKind::KeyfileRemoved));
        app.db.file().unwrap().verify_audit().unwrap();
    }

    /// Gemerkte Anmeldung mit Schlüsseldatei: Anlegen fragt erst nach Kennwort und Schlüsseldatei
    /// (falsches Kennwort: Meldung, nichts angelegt), danach ist der Bereich auch mit der
    /// Schlüsseldatei wiederherstellbar, über den Dialog.
    #[test]
    fn keyfile_confirm_then_restore_with_keyfile() {
        use crate::dbfile::file::{DbFile, Login};
        use crate::dbfile::personal::PersonalState;
        use crate::dialogs::personal as p;
        let (_g, mut app) = demo_app(Some("bearbeiter"));
        let key = test_dir().join("bearbeiter.key");
        crate::dbfile::file::create_keyfile(&key).unwrap();
        let hash = crate::dbfile::file::keyfile_hash(&key).unwrap();
        app.db.file().unwrap().set_own_keyfile(&Login { password: DEMO_USER_PASSWORD.into(), ..Default::default() }, Some(hash.clone())).unwrap();
        // Wie mit gemerktem Kontoschlüssel angemeldet: die Schlüsseldatei ist unbekannt
        let demo = app.demo.as_ref().unwrap();
        let (_, kek) = DbFile::open(&demo.file, "bearbeiter", &Login { password: DEMO_USER_PASSWORD.into(), keyfile: Some(hash.clone()), ..Default::default() }).unwrap();
        let file = DbFile::open_with_kek(&demo.file, "bearbeiter", &kek).unwrap();
        let local = crate::dbfile::local::LocalState::open(&demo.dir, &file.db_id()).unwrap();
        app.db = Box::new(crate::dbfile::store::FileStore::new(file, local));
        app.reload_all();
        assert!(app.db.file().unwrap().needs_keyfile_confirm());
        p::create(&mut app);
        settled(&mut app);
        // Den Dialog aus der App nehmen, damit `submit` die App ändern darf
        let i = app.dialogs.iter_mut().position(|d| d.as_any().is_some_and(|a| a.is::<p::KeyfileConfirmDlg>())).expect("Rückfrage Kennwort und Schlüsseldatei");
        let mut boxed = app.dialogs.remove(i);
        let d = boxed.as_any().and_then(|a| a.downcast_mut::<p::KeyfileConfirmDlg>()).unwrap();
        d.path = key.display().to_string();
        d.password = "falsch-falsch".into();
        assert!(d.submit(&mut app), "falsches Kennwort: bleibt offen");
        assert!(d.error.is_some() && app.personal.is_none());
        d.password = DEMO_USER_PASSWORD.into();
        assert!(!d.submit(&mut app), "{:?}", d.error);
        assert!(app.personal.is_some(), "angelegt");
        assert!(app.new_dialogs.iter_mut().any(|d| d.as_any().is_some_and(|a| a.is::<p::CodeDlg>())), "Code angezeigt");
        app.dialogs.clear();
        app.new_dialogs.clear();
        // Reset durch den Administrator, eigener Kennwortwechsel, dann mit der Schlüsseldatei zurück
        let bearbeiter = app.db.file().unwrap().me().id;
        demo_admin(&app).db().reset_password(&bearbeiter, "start-kennwort-1").unwrap();
        let s = reopen_as(&app, "bearbeiter", "start-kennwort-1");
        s.db().change_own_password(&Login { password: "start-kennwort-1".into(), ..Default::default() }, "bearbeiter-neu-1").unwrap();
        app.db = Box::new(s);
        app.reload_all();
        assert!(matches!(app.db.file().unwrap().personal_state(), PersonalState::Locked { has_keyfile_recovery: true, has_code: true, .. }));
        let items = dialog_items(&mut app, p::open_restore);
        assert!(top_of(&items, p::via_keyfile()).is_some() && top_of(&items, p::via_code()).is_some(), "beide Wege: {items:?}");
        let r = app.dialogs.iter_mut().find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<p::RestoreDlg>())).unwrap();
        r.via = p::Via::Keyfile;
        r.path = key.display().to_string();
        click_on(&mut app, p::restore_button(), egui::PointerButton::Primary);
        assert!(app.personal.is_some(), "mit der Schlüsseldatei wieder offen");
        // Nach dem Reset ohne Schlüsseldatei: die Bindung entfällt, neuer Schlüssel und neuer Code
        let kind = app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<p::CodeDlg>()).map(|c| c.kind()));
        assert_eq!(kind, Some(p::CodeKind::Restored));
        assert!(app.pending_code.as_ref().is_some_and(|c| c.kind == p::CodeKind::Restored));
        // Ohne Schlüsseldatei ist dieser Code der einzige Weg zurück: die rote Warnung steht da
        let items = settled(&mut app);
        assert!(items.iter().any(|(l, _, _)| l.contains(t("Ohne Schlüsseldatei ist der Bereich", "Without a key file the area"))), "{items:?}");
    }

    /// Der Code des offenen Code-Dialogs, falls einer offen ist.
    fn open_code(app: &mut App) -> Option<String> {
        app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<crate::dialogs::personal::CodeDlg>()).map(|c| c.code.clone()))
    }

    /// Neuen Wiederherstellungscode über das Menü erzeugen (mit Rückfrage); liefert ihn.
    fn renew_via_menu(app: &mut App) -> String {
        crate::dialogs::personal::renew_code(app);
        settled(app);
        click_on(app, t("Ja", "Yes"), egui::PointerButton::Primary);
        open_code(app).expect("Code-Dialog")
    }

    /// Ein unbestätigter Code übersteht das Sperren: nach dem Entsperren ist derselbe Code wieder
    /// da, erst die Bestätigung räumt ihn weg. Beim Schließen der Datenbank geht er verloren, mit
    /// Hinweis im Logbuch und in der Statuszeile, nie mit dem Code selbst.
    #[test]
    fn pending_code_survives_lock() {
        use crate::dialogs::personal as p;
        let (_g, mut app) = demo_app(None);
        let code = renew_via_menu(&mut app);
        assert!(app.pending_code.as_ref().is_some_and(|x| x.code == code));
        app.lock();
        settled(&mut app);
        assert!(open_code(&mut app).is_none(), "gesperrt: nichts zu sehen");
        assert!(app.unlock(&crate::dbfile::file::Login { password: "demo".into(), ..Default::default() }), "entsperrt");
        let items = settled(&mut app);
        assert_eq!(open_code(&mut app).as_deref(), Some(code.as_str()), "derselbe Code wieder da");
        assert!(items.iter().any(|(l, _, _)| l == &code), "{items:?}");
        click_on(&mut app, p::code_saved(), egui::PointerButton::Primary);
        assert!(app.pending_code.is_none() && open_code(&mut app).is_none(), "bestätigt");
        // Nach dem Bestätigen bringt ein weiteres Sperren nichts zurück
        app.lock();
        assert!(app.unlock(&crate::dbfile::file::Login { password: "demo".into(), ..Default::default() }));
        settled(&mut app);
        assert!(open_code(&mut app).is_none());
        // Schließen der Datenbank ohne Bestätigung: Hinweis, kein Code
        let code = renew_via_menu(&mut app);
        let demo = (app.demo.as_ref().unwrap().dir.clone(), app.db.file().unwrap().db_id());
        app.close_db();
        assert!(app.pending_code.is_none() && open_code(&mut app).is_none());
        let note = p::unconfirmed_note();
        assert!(app.status.contains(&note), "{}", app.status);
        let log: Vec<String> = crate::dbfile::local::LocalState::open(&demo.0, &demo.1).unwrap().load_log("2000-01-01", "2100-01-01").into_iter().map(|e| e.message).collect();
        assert!(log.iter().any(|m| m.contains(&note)), "{log:?}");
        assert!(!log.iter().any(|m| m.contains(&code)) && !app.status.contains(&code), "nie der Code");
    }

    /// Beenden mit unbestätigtem Code: der Code-Dialog fragt; "Zurück" bleibt, ohne Code beendet
    /// es ohne Frage.
    #[test]
    fn quit_with_pending_code_asks() {
        use crate::dialogs::personal as p;
        let (_g, mut app) = demo_app(None);
        renew_via_menu(&mut app);
        app.pending_code.as_mut().unwrap().quit_asked = true;
        let items = settled(&mut app);
        assert!(items.iter().any(|(l, _, _)| l == p::quit_question()), "{items:?}");
        click_on(&mut app, t("Zurück", "Back"), egui::PointerButton::Primary);
        assert!(!app.pending_code.as_ref().unwrap().quit_asked && !app.quit_confirmed);
        app.pending_code.as_mut().unwrap().quit_asked = true;
        click_on(&mut app, t("Trotzdem beenden", "Quit anyway"), egui::PointerButton::Primary);
        assert!(app.quit_confirmed);
    }

    /// Anmeldung mit gesperrtem Bereich: Meldung im Logbuch und in der Statuszeile.
    #[test]
    fn locked_area_noted_at_login() {
        let (_g, mut app) = demo_app(None);
        let leser = app.db.file().unwrap().users().into_iter().find(|u| u.username == "leser").unwrap().id;
        app.db.file().unwrap().reset_password(&leser, "start-kennwort-1").unwrap();
        app.db = Box::new(reopen_as(&app, "leser", "start-kennwort-1"));
        app.reload_all();
        app.note_locked_personal();
        let note = crate::dialogs::personal::locked_note(true);
        assert!(app.status.contains(&note), "{}", app.status);
        assert!(log_messages(&app).iter().any(|e| e.contains(&note)));
    }
}

