//! Updates in der Oberfläche: Hilfe > Nach Updates suchen, Prüfung bei jedem Start, Angebot
//! "Update verfügbar", danach Neustart. Bei zentraler Verteilung (system.msi) nur eine Meldung.
//!
//! Geprüft wird im Hintergrund (`check_server_with` bei einer Datenbank auf einem Server, sonst `check_git_with`, samt `server_cap`), das Ergebnis holt
//! `App::poll_update` in jedem Bild ab. Das Angebot steht in `App::update.offer`, der Dialog
//! zeichnet nur diesen Zustand.

use crate::app::{App, DialogView};
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::update::{self, Cap, Found, FromServer, GitAccess};
use egui::{vec2, RichText};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

/// Einstellungen je PC in `databases.json` (`dbreg::GLOBAL_KEYS`): `"0"` schaltet die
/// automatische Prüfung ab, fehlt = an. Zeitpunkt der letzten erfolgreichen Prüfung in
/// Unix-Sekunden (nur zur Auskunft, die automatische Prüfung läuft bei jedem Start).
pub const CHECK_KEY: &str = "UpdateCheck";
pub const LAST_KEY: &str = "UpdateLast";
/// Eigene Adresse der Releases, wie sie im Browser steht (leer = die eingebaute), Benutzer und Passwort
/// oder Token (`update::seal_pass`). Ebenfalls je PC.
pub const URL_KEY: &str = "UpdateUrl";
pub const USER_KEY: &str = "UpdateUser";
pub const PASS_KEY: &str = "UpdatePass";

/// Ziel der Einträge im Logbuch.
const LOG_TARGET: &str = "Remoteject.Update";

/// Ergebnis der Prüfung: neuere Version samt Grenze aus den Servern der Liste.
type CheckResult = Result<Option<(Found, Cap)>, String>;

/// Laufende Prüfung.
pub struct Check {
    /// Von Hand angestoßen (oder hochgestuft): jedes Ergebnis wird gemeldet
    pub manual: bool,
    rx: Receiver<CheckResult>,
    access: GitAccess,
    key: String,
}

/// Angebot "Update verfügbar".
pub struct Offer {
    /// Kennung des Dialogs, der dieses Angebot zeigt
    id: u64,
    pub found: Found,
    access: GitAccess,
    key: String,
    work: Option<Receiver<Result<(), String>>>,
    /// exe getauscht, die Frage nach dem Neustart steht
    pub installed: bool,
    pub error: Option<String>,
}

impl Offer {
    pub fn busy(&self) -> bool {
        self.work.is_some()
    }
}

/// Startet die neue exe mit `--nach-update <pid>`.
pub type Restart = fn(&Path, u32) -> Result<(), String>;

/// Zustand der Updates im Programm (`App::update`).
pub struct UpdateState {
    pub check: Option<Check>,
    pub offer: Option<Offer>,
    /// Programmdatei, die getauscht wird und neben der der Marker liegt
    pub exe: PathBuf,
    /// Austauschbar, damit kein Test je ein echtes Remoteject.exe startet
    pub restart: Restart,
    /// Zuletzt gezeigte Meldung (für Tests und die Statuszeile)
    pub last_message: Option<String>,
    next_id: u64,
    /// Automatisch schon gefragt: Server-Adressen, leer = Releases auf Gitea
    asked: Vec<String>,
    /// Lebt, solange ein Dialog das Angebot zeigt. Anmeldung, Sperre und Datenbankwechsel werfen
    /// alle Dialoge weg; dann öffnet `poll_update` ihn neu.
    alive: std::sync::Weak<()>,
    /// In dieser Sitzung eingespielte Version (exe getauscht, gilt nach dem Neustart)
    installed_version: Option<String>,
}

impl Default for UpdateState {
    fn default() -> Self {
        #[cfg(not(test))]
        let (exe, restart): (PathBuf, Restart) = (std::env::current_exe().unwrap_or_default(), start_new_exe);
        // In Tests nie die Testprogrammdatei tauschen und nichts wirklich starten
        #[cfg(test)]
        let (exe, restart): (PathBuf, Restart) = (std::env::temp_dir().join("rdpm-update-keine-exe").join("Remoteject.exe"), tests::record_restart);
        UpdateState { check: None, offer: None, exe, restart, last_message: None, next_id: 0, asked: Vec::new(), alive: std::sync::Weak::new(), installed_version: None }
    }
}


/// Neue exe mit `--nach-update <pid>`: sie wartet, bis dieser Prozess beendet ist.
#[cfg(not(test))]
fn start_new_exe(exe: &Path, pid: u32) -> Result<(), String> {
    std::process::Command::new(exe).arg("--nach-update").arg(pid.to_string()).spawn().map(|_| ()).map_err(|e| format!("{}: {e}", exe.display()))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Version schon eingespielt, sie gilt nach dem nächsten Start.
fn installed_text(version: &str) -> String {
    tf("Version {} ist installiert und gilt nach dem nächsten Start.", "Version {} is installed and takes effect after the next start.", &[version])
}

/// Text der manuellen Prüfung ohne brauchbare Adresse (nichts eingebaut, nichts oder Unlesbares eingetragen).
pub fn no_access_text() -> &'static str {
    t(
        "Für die Suche nach Updates fehlt eine gültige Adresse. Eintragen lässt sie sich unter Optionen > Einstellungen > Allgemein > LiveUpdate.",
        "A valid address is missing for the update check. It can be entered under Options > Settings > General > LiveUpdate.",
    )
}

/// Der Administrator hat die Updates für diese Datenbank abgeschaltet.
pub fn update_service_off() -> &'static str {
    t(
        "Der Update-Dienst ist für diese Datenbank ausgeschaltet. Ein Administrator schaltet ihn unter Optionen > Datenbank-Einstellungen > Update-Dienst ein.",
        "The update service is turned off for this database. An administrator can turn it on under Options > Database settings > Update service.",
    )
}

/// Statuszeile, solange eine Prüfung von Hand läuft.
fn checking_text() -> &'static str {
    t("Suche nach Updates ...", "Checking for updates ...")
}

pub fn up_to_date_text() -> String {
    tf("Remoteject ist aktuell (Version {}).", "Remoteject is up to date (version {}).", &[update::OWN_VERSION])
}

/// Frage nach dem Austausch, mit der Zahl offener Verbindungen.
pub fn restart_question(open: usize) -> String {
    let q = t("Update installiert. Jetzt neu starten?", "Update installed. Restart now?");
    match open {
        0 => q.to_string(),
        1 => format!("{q} {}", t("1 offene Verbindung wird dabei getrennt.", "1 open connection will be disconnected.")),
        n => format!("{q} {}", tf("{} offene Verbindungen werden dabei getrennt.", "{} open connections will be disconnected.", &[&n.to_string()])),
    }
}

/// Zentral verteilt (system.msi): nur melden, ausgetauscht wird über die Softwareverteilung.
pub fn managed_text(version: &str) -> String {
    tf(
        "Version {} ist verfügbar. Diese Installation wird zentral verteilt, das Update kommt deshalb über die IT und nicht über Remoteject.",
        "Version {} is available. This installation is managed centrally, so the update comes from IT and not through Remoteject.",
        &[version],
    )
}

impl App {
    /// Hilfe > Nach Updates suchen (`manual`) oder automatisch: bei einer Datenbank auf einem Server fragt es ihn, sonst Gitea.
    pub fn check_for_update(&mut self, manual: bool) {
        self.check_for_update_key(update::PUBLIC_KEY_HEX, manual);
    }

    fn check_for_update_key(&mut self, key: &str, manual: bool) {
        let access = self.update_access();
        let Some(files) = self.db.remote().map(|r| r.client_files()) else {
            return self.check_for_update_access(access, key, manual);
        };
        if self.update.check.is_some() {
            return self.upgrade_check(manual);
        }
        if !self.update_service_on() {
            if manual {
                self.update_message(update_service_off().to_string());
            }
        } else if manual || self.update_auto_on() {
            self.start_check(Some(files), access, key, manual);
        }
    }

    /// Update-Dienst der geöffneten Datenbank (Datenbank-Einstellungen) eingeschaltet?
    pub fn update_service_on(&self) -> bool {
        self.db.file().is_none_or(|f| super::dbsettings::updates_on(&f.db_settings()))
    }

    /// Automatisch, in jedem Bild gerufen: je Quelle einmal, sobald die Datenbank offen ist (vorher weiß niemand,
    /// welcher Server gefragt werden soll).
    pub fn auto_update_check(&mut self) {
        if self.update.check.is_some() || self.locked || !(self.db_ready() || self.no_db()) {
            return;
        }
        let from = self.db.remote().map(|r| r.url()).unwrap_or_default();
        if !self.update.asked.contains(&from) {
            self.update.asked.push(from);
            self.check_for_update(false);
        }
    }

    /// Zugang nach den Einstellungen dieses PCs.
    pub fn update_access(&self) -> Option<GitAccess> {
        let get = |k: &str| self.db_reg.ui.get(k).map_or("", String::as_str);
        update::access_with(get(URL_KEY), get(USER_KEY), &update::plain_pass(get(PASS_KEY)), update::builtin())
    }

    /// `check_for_update` mit wählbarem Zugang (`None`: es gibt keinen brauchbaren). Automatisch nur, wenn
    /// eingeschaltet.
    pub fn check_for_update_access(&mut self, access: Option<GitAccess>, key: &str, manual: bool) {
        if self.update.check.is_some() {
            self.upgrade_check(manual);
            return;
        }
        if !manual && !self.update_auto_on() {
            return;
        }
        match access {
            Some(access) => self.check_for_update_with(access, key, manual),
            None if manual => self.update_message(no_access_text().to_string()),
            None => {}
        }
    }

    /// Klick während einer laufenden Prüfung: deren Ergebnis wird gemeldet, keine zweite.
    fn upgrade_check(&mut self, manual: bool) {
        if let Some(c) = self.update.check.as_mut().filter(|_| manual) {
            c.manual = true;
            self.status = checking_text().into();
        }
    }

    /// Mit der system.msi installiert? Dann kommen Updates über die Softwareverteilung.
    pub fn update_managed(&self) -> bool {
        self.update.exe.parent().is_some_and(update::managed)
    }

    /// Automatische Prüfung (einmal nach jedem Start) eingeschaltet? Bei zentraler Verteilung nie.
    fn update_auto_on(&self) -> bool {
        !self.update_managed() && self.db_reg.ui.get(CHECK_KEY).is_none_or(|v| v.trim() != "0")
    }

    /// Prüft im Hintergrund gegen das Repo aus `access` mit dem öffentlichen Schlüssel `key`. Läuft
    /// schon eine Prüfung, wird sie bei `manual` hochgestuft statt eine zweite zu starten.
    pub fn check_for_update_with(&mut self, access: GitAccess, key: &str, manual: bool) {
        if self.update.check.is_some() {
            self.upgrade_check(manual);
            return;
        }
        self.start_check(None, Some(access), key, manual);
    }

    /// Mit `files` beim Remoteject-Server, ist der dafür zu alt oder gibt es keinen, bei Gitea.
    fn start_check(&mut self, files: Option<update::ServerFiles>, access: Option<GitAccess>, key: &str, manual: bool) {
        let (tx, rx) = std::sync::mpsc::channel();
        let (access_t, key_t) = (access.clone(), key.to_string());
        let reg = self.db_reg.clone();
        std::thread::spawn(move || {
            let answer = files.map_or(Ok(FromServer::TooOld), |f| update::check_server_with(&f, update::OWN_VERSION, &key_t));
            let found = answer.and_then(|a| match (a, access_t) {
                (FromServer::New(f), _) => Ok(Some(f)),
                (FromServer::Nothing, _) => Ok(None),
                (FromServer::TooOld, Some(git)) => update::check_git_with(&git, update::OWN_VERSION, &key_t),
                (FromServer::TooOld, None) => Err(no_access_text().to_string()),
            });
            // Die Server fragen kostet Zeit und ist nur bei einem Fund nötig
            let _ = tx.send(found.map(|f| f.map(|f| (f, update::server_cap(&reg)))));
        });
        let access = access.unwrap_or_default();
        self.update.check = Some(Check { manual, rx, access, key: key.into() });
        if manual {
            self.status = checking_text().into();
        }
    }

    /// Ergebnisse aus dem Hintergrund abholen: Prüfung und Austausch.
    pub fn poll_update(&mut self, ctx: &egui::Context) {
        self.poll_update_check();
        self.poll_update_work();
        self.reopen_offer_dialog();
        if self.update.check.is_some() || self.update.offer.as_ref().is_some_and(Offer::busy) {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    fn poll_update_check(&mut self) {
        let Some(c) = self.update.check.as_ref() else { return };
        let res = match c.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(t("Die Update-Prüfung ist abgebrochen.", "The update check was aborted.").into()),
        };
        let Some(Check { manual, access, key, .. }) = self.update.check.take() else { return };
        // Nur eine erfolgreiche Prüfung zählt: ohne Netz oder mit einem nicht erreichbaren Server
        // wird beim nächsten Start wieder geprüft
        let success = match &res {
            Ok(None) => true,
            Ok(Some((_, cap))) => !matches!(cap, Cap::Unknown { .. }),
            Err(_) => false,
        };
        if success {
            self.set_cfg(LAST_KEY, &now_secs().to_string());
        }
        match res {
            Ok(None) => self.update_report(manual, up_to_date_text()),
            Err(e) => self.update_report(manual, e),
            // Schon eingespielt, gilt nach dem Neustart: nicht noch einmal anbieten
            Ok(Some((found, _))) if self.update.installed_version.as_deref() == Some(found.manifest.version.as_str()) => {
                self.update_report(manual, installed_text(&found.manifest.version));
            }
            Ok(Some((found, cap))) => match update::allowed(&found.manifest.version, &cap) {
                Err(text) => self.update_report(manual, text),
                Ok(()) if self.update_managed() => self.update_report(manual, managed_text(&found.manifest.version)),
                Ok(()) => self.open_offer(found, access, key),
            },
        }
        if manual && self.status == checking_text() {
            self.status.clear();
        }
    }

    /// Von Hand: Meldung. Automatisch: still, nur ins Logbuch.
    fn update_report(&mut self, manual: bool, text: String) {
        if manual {
            self.update_message(text);
        } else {
            self.log("Info", &format!("Updates: {text}"), LOG_TARGET);
        }
    }

    fn update_message(&mut self, text: String) {
        self.info("Updates", &text);
        self.update.last_message = Some(text);
    }

    /// Angebot merken und zeigen, sobald das Hauptfenster bedienbar ist. Ein älteres Angebot wird
    /// ersetzt, außer es lädt gerade oder ist schon installiert (dann steht dort die Frage nach
    /// dem Neustart).
    fn open_offer(&mut self, found: Found, access: GitAccess, key: String) {
        if self.update.offer.as_ref().is_some_and(|o| o.busy() || o.installed) {
            return;
        }
        self.update.next_id += 1;
        let id = self.update.next_id;
        self.update.offer = Some(Offer { id, found, access, key, work: None, installed: false, error: None });
        // Der Dialog eines ersetzten Angebots geht von selbst zu (andere Kennung)
        self.update.alive = std::sync::Weak::new();
        self.reopen_offer_dialog();
    }

    /// Steht ein Angebot ohne lebenden Dialog (neu, oder Anmeldung, Sperre oder Datenbankwechsel
    /// haben die Dialoge weggeworfen), den Dialog in seinem jetzigen Zustand öffnen. Nur wenn das
    /// Hauptfenster bedienbar ist: nicht am Anmelde- oder Sperrbildschirm.
    fn reopen_offer_dialog(&mut self) {
        let Some(id) = self.update.offer.as_ref().map(|o| o.id) else { return };
        let usable = !self.locked && (self.db_ready() || self.no_db());
        if !usable || self.update.alive.upgrade().is_some() {
            return;
        }
        let alive = std::sync::Arc::new(());
        self.update.alive = std::sync::Arc::downgrade(&alive);
        self.open_dialog(Box::new(UpdateDlg { id, _alive: alive }));
    }

    /// "Jetzt aktualisieren": exe im Hintergrund tauschen.
    pub fn update_install(&mut self) {
        let exe = self.update.exe.clone();
        let Some(offer) = self.update.offer.as_mut().filter(|o| !o.busy() && !o.installed) else { return };
        offer.error = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let (found, access, key) = (offer.found.clone(), offer.access.clone(), offer.key.clone());
        std::thread::spawn(move || {
            let _ = tx.send(update::install_with(&found, &access, &exe, &key));
        });
        offer.work = Some(rx);
    }

    fn poll_update_work(&mut self) {
        let Some(offer) = self.update.offer.as_mut() else { return };
        let Some(rx) = offer.work.as_ref() else { return };
        let res = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(t("Das Update ist abgebrochen.", "The update was aborted.").into()),
        };
        offer.work = None;
        let version = offer.found.manifest.version.clone();
        match res {
            Err(e) => offer.error = Some(e),
            Ok(()) => {
                offer.installed = true;
                self.update.installed_version = Some(version.clone());
                self.log("Info", &tf("Update installiert -> Version {}", "Update installed -> version {}", &[&version]), LOG_TARGET);
            }
        }
    }

    /// "Jetzt neu starten": neue exe mit `--nach-update <pid>` starten, dann beenden.
    pub fn update_restart(&mut self) {
        if !self.update.offer.as_ref().is_some_and(|o| o.installed) {
            return;
        }
        // Erst fertig speichern: zwei laufende Programme teilten sich sonst die Cache-Kopie
        self.saved_before_update(|app| match (app.update.restart)(&app.update.exe, std::process::id()) {
            Ok(()) => {
                app.update.offer = None;
                app.quit_for_update();
            }
            Err(e) => app.update_failed(e),
        });
    }

    fn saved_before_update(&mut self, then: impl FnOnce(&mut App) + 'static) {
        self.flush_account_soon();
        self.when_saved(true, then);
    }

    fn update_failed(&mut self, e: String) {
        self.saves.quit_anyway = false;
        if let Some(o) = self.update.offer.as_mut() {
            o.error = Some(e);
        }
    }

    /// Beenden wie Datei > Beenden, ohne Rückfrage (die Frage war das Angebot). `on_exit` sichert
    /// dabei wie gewohnt automatisch.
    fn quit_for_update(&mut self) {
        self.saves.saved_for_quit = true;
        self.quit_confirmed = true;
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

/// Testschalter für Fotos (`REMOTEJECT_DIALOG=update`): Angebot mit Beispieldaten.
pub fn demo(app: &mut App) {
    let (a, b, _) = update::version(update::OWN_VERSION).unwrap_or((5, 0, 0));
    let manifest = update::Manifest { version: format!("{a}.{}.1", b + 1), sha256: String::new(), size: 0, msi_sha256: String::new(), msi_size: 0, sig: String::new() };
    app.open_offer(Found { manifest, zip_url: String::new(), server: None }, GitAccess::default(), String::new());
}

/// Dialog "Update verfügbar": zeichnet `App::update.offer` mit Kennung `id`.
struct UpdateDlg {
    id: u64,
    /// Hält `UpdateState::alive` am Leben, solange es diesen Dialog gibt
    _alive: std::sync::Arc<()>,
}

enum Action {
    Install,
    Restart,
    Close,
}

impl DialogView for UpdateDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let Some(offer) = app.update.offer.as_ref().filter(|o| o.id == self.id) else { return false };
        let dark = app.dark();
        let blue = app.pal.label_blue;
        let open_conns = app.sessions.active_count();
        let (installed, busy) = (offer.installed, offer.busy());
        let new_version = offer.found.manifest.version.clone();
        let error = offer.error.clone();
        let mut open = true;
        let mut action = None;
        let title = t("Update verfügbar", "Update available");
        crate::ui_util::titled(
            ctx,
            egui::Window::new(title).id(egui::Id::unique(("update_dlg", self.id))).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).fixed_size(vec2(460.0, 0.0)),
            Glyph::Refresh,
            title,
            // Während Download oder Austausch kein Schließen
            if busy { None } else { Some(&mut open) },
            |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), egui::Sense::hover());
                    icons::paint(ui.painter(), r, Glyph::Refresh, dark);
                    ui.label(RichText::new(title).size(17.0).color(blue));
                });
                ui.add_space(6.0);
                egui::Grid::new("update_grid").num_columns(2).spacing(vec2(12.0, 6.0)).show(ui, |ui| {
                    ui.label(t("Installiert:", "Installed:"));
                    ui.label(format!("{} {}", t("Version", "Version"), update::OWN_VERSION));
                    ui.end_row();
                    ui.label(t("Neu:", "New:"));
                    ui.label(RichText::new(format!("{} {new_version}", t("Version", "Version"))).strong());
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.label(t("Die neue Programmdatei ist vom Herausgeber signiert und wird vor dem Austausch geprüft.", "The new program file is signed by the publisher and is checked before it is replaced."));
                if installed {
                    ui.add_space(6.0);
                    ui.label(RichText::new(restart_question(open_conns)).strong());
                }
                if busy {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(t("Wird geladen und geprüft ...", "Downloading and checking ..."));
                    });
                }
                if let Some(e) = &error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(e.as_str()).color(ui.visuals().error_fg_color));
                }
                ui.add_space(8.0);
                ui.separator();
                crate::ui_util::footer_right(ui, |ui| {
                    if installed {
                        if crate::ui_util::icon_button(ui, Glyph::Cancel, t("Beim nächsten Start", "On next start"), true).clicked() {
                            action = Some(Action::Close);
                        }
                        if crate::ui_util::icon_button(ui, Glyph::Refresh, t("Jetzt neu starten", "Restart now"), true).clicked() {
                            action = Some(Action::Restart);
                        }
                    } else {
                        if crate::ui_util::icon_button(ui, Glyph::Cancel, t("Später", "Later"), !busy).clicked() {
                            action = Some(Action::Close);
                        }
                        if crate::ui_util::icon_button(ui, Glyph::Check, t("Jetzt aktualisieren", "Update now"), !busy).clicked() {
                            action = Some(Action::Install);
                        }
                    }
                });
            },
        );
        if !open {
            action = Some(Action::Close);
        }
        match action {
            Some(Action::Install) => app.update_install(),
            Some(Action::Restart) => app.update_restart(),
            Some(Action::Close) => {
                app.update.offer = None;
                return false;
            }
            None => {}
        }
        app.update.offer.as_ref().is_some_and(|o| o.id == self.id)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::update::testgitea::{FakeGitea, TOKEN};
    use std::cell::RefCell;

    thread_local! {
        /// Was die Hooks dieses Test-Threads gestartet hätten
        static STARTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub fn record_restart(exe: &Path, pid: u32) -> Result<(), String> {
        STARTED.with(|s| s.borrow_mut().push(format!("{} --nach-update {pid}", exe.display())));
        Ok(())
    }

    fn started() -> Vec<String> {
        STARTED.with(|s| s.borrow().clone())
    }

    fn key() -> ed25519_dalek::SigningKey {
        ed25519_dalek::SigningKey::generate(&mut rand::rngs::OsRng)
    }

    fn public_of(k: &ed25519_dalek::SigningKey) -> String {
        crate::dbfile::file::to_hex(&k.verifying_key().to_bytes())
    }

    /// Datenordner je Test unter dem Temp-Ordner.
    fn dir_of(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rdpm-t4-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Angemeldetes Programm im Testordner, die exe zum Tauschen liegt in `<dir>\prog`.
    fn setup(name: &str) -> (App, std::sync::MutexGuard<'static, ()>, PathBuf) {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = dir_of(name);
        let mut app = crate::testutil::open_app(&dir);
        let prog = dir.join("prog");
        std::fs::create_dir_all(&prog).unwrap();
        std::fs::write(prog.join("Remoteject.exe"), b"MZ alt").unwrap();
        app.update.exe = prog.join("Remoteject.exe");
        STARTED.with(|s| s.borrow_mut().clear());
        (app, g, dir)
    }

    /// Wartet, bis Prüfung und Arbeit im Hintergrund fertig sind.
    fn settle(app: &mut App) {
        let ctx = app.ctx.clone();
        let t0 = std::time::Instant::now();
        loop {
            app.poll_update(&ctx);
            if app.update.check.is_none() && !app.update.offer.as_ref().is_some_and(Offer::busy) {
                return;
            }
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "Update hängt");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn saved_last(dir: &Path) -> Option<String> {
        crate::dbreg::Registry::load(dir).ui.get(LAST_KEY).cloned()
    }

    #[test]
    fn manual_check_without_address() {
        let (mut app, _g, dir) = setup("noaccess");
        app.check_for_update_access(None, update::PUBLIC_KEY_HEX, true);
        assert!(app.update.check.is_none());
        assert_eq!(app.update.last_message.as_deref(), Some(no_access_text()));
        assert_eq!(app.new_dialogs.len(), 1, "Meldung");
        // Automatisch: still
        app.update.last_message = None;
        app.new_dialogs.clear();
        app.check_for_update_access(None, update::PUBLIC_KEY_HEX, false);
        assert!(app.update.check.is_none() && app.update.last_message.is_none() && app.new_dialogs.is_empty());
        assert_eq!(saved_last(&dir), None);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offer_opens_dialog_and_sets_last() {
        let (mut app, _g, dir) = setup("offer");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), false);
        settle(&mut app);
        let offer = app.update.offer.as_ref().expect("Angebot");
        assert_eq!(offer.found.manifest.version, "99.0.1");
        assert_eq!(app.new_dialogs.len(), 1, "Dialog offen");
        assert!(app.update.last_message.is_none(), "keine Meldung");
        let last: u64 = saved_last(&dir).expect("UpdateLast").parse().unwrap();
        assert!(now_secs().abs_diff(last) < 60, "{last}");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Läuft schon eine automatische Prüfung, stuft der Klick sie hoch: keine zweite, das
    /// Ergebnis kommt als Meldung.
    #[test]
    fn manual_click_upgrades_running_check() {
        let (mut app, _g, dir) = setup("upgrade");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, update::OWN_VERSION, b"MZ gleich");
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), false);
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), true);
        settle(&mut app);
        assert_eq!(app.update.last_message, Some(up_to_date_text()));
        assert!(app.update.last_message.as_deref().unwrap().starts_with("Remoteject ist aktuell (Version "));
        assert_eq!(g.requests().iter().filter(|p| p.ends_with("/releases/latest")).count(), 1, "nur eine Prüfung");
        assert!(saved_last(&dir).is_some(), "aktuell zählt als erfolgreich");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_check_keeps_last() {
        let (mut app, _g, dir) = setup("failed");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        // Automatisch: still, nur im Logbuch
        app.check_for_update_with(g.access("falsch"), &public_of(&k), false);
        settle(&mut app);
        assert!(app.update.offer.is_none() && app.update.last_message.is_none() && app.new_dialogs.is_empty());
        assert_eq!(saved_last(&dir), None);
        // Von Hand: Meldung mit dem Fehler
        app.check_for_update_with(g.access("falsch"), &public_of(&k), true);
        settle(&mut app);
        assert!(app.update.last_message.as_deref().is_some_and(|m| m.contains("verweigert")), "{:?}", app.update.last_message);
        assert_eq!(saved_last(&dir), None);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn held_back_offer_is_silent_when_automatic() {
        let (mut app, _g, dir) = setup("heldback");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        // Server der Liste mit der eigenen Version: das Release ist neuer
        let srv = crate::testutil::TestServer::start(&dir, false);
        app.db_reg.list.push(crate::dbreg::Entry { path: String::new(), name: "Team".into(), user: "admin".into(), keyfile: String::new(), last_used: 0, remembered_id: None, url: srv.url() });
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), false);
        settle(&mut app);
        assert!(app.update.offer.is_none() && app.update.last_message.is_none() && app.new_dialogs.is_empty(), "still");
        assert!(saved_last(&dir).is_some(), "zurückgehalten zählt als erfolgreich");
        // Von Hand: welcher Server zuerst
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), true);
        settle(&mut app);
        let m = app.update.last_message.clone().unwrap_or_default();
        assert!(m.contains("Erst den Server aktualisieren") && m.contains("99.0.1"), "{m}");
        assert!(app.update.offer.is_none());
        // Server nicht erreichbar: nichts anbieten und die letzte Prüfung nicht merken
        drop(srv);
        app.db_reg.ui.remove(LAST_KEY);
        app.db_reg.save(&dir).unwrap();
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), false);
        settle(&mut app);
        assert!(app.update.offer.is_none());
        assert_eq!(saved_last(&dir), None);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Zwei offene Test-Tabs (Sitzungen ohne Prozess).
    fn open_two_sessions(app: &mut App) {
        let c = crate::model::Connection::new(crate::model::ROOT_FOLDER, crate::model::Protocol::Rdp);
        for id in [901, 902] {
            let spec = app.build_spec(&c, None);
            app.sessions.list.push(crate::session::Session {
                id,
                title: spec.name.clone(),
                spec,
                pid: 0,
                hwnd: None,
                embed: true,
                state: crate::session::SessState::Connected,
                started: std::time::Instant::now(),
                connected_at: None,
                min_wait: std::time::Duration::ZERO,
                max_wait: std::time::Duration::ZERO,
                window_class: None,
                temp_files: Vec::new(),
                cred_host: None,
                reconnect: false,
                user_closed: false,
                no_retry: false,
                logoff_requested: None,
                last_rect: None,
                focus_pending: false,
                error: None,
                putty_profile: None,
                skip_titles: Vec::new(),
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
            });
            app.tabs.push(crate::app::Tab::Session { id });
        }
    }

    #[test]
    fn restart_question_names_open_connections() {
        let (mut app, _g, dir) = setup("restart");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        open_two_sessions(&mut app);
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), true);
        settle(&mut app);
        assert!(app.update.offer.is_some(), "Angebot");
        app.update_install();
        settle(&mut app);
        let offer = app.update.offer.as_ref().unwrap();
        assert!(offer.installed && offer.error.is_none(), "{:?}", offer.error);
        assert_eq!(std::fs::read(&app.update.exe).unwrap(), b"MZ neu", "getauscht");
        // Neugestartet wird erst auf Nachfrage
        assert!(started().is_empty() && !app.quit_confirmed);
        let q = restart_question(app.sessions.active_count());
        assert_eq!(q, "Update installiert. Jetzt neu starten? 2 offene Verbindungen werden dabei getrennt.");
        assert_eq!(restart_question(0), "Update installiert. Jetzt neu starten?");
        app.update_restart();
        assert_eq!(started(), vec![format!("{} --nach-update {}", app.update.exe.display(), std::process::id())]);
        assert!(app.quit_confirmed && app.update.offer.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fehler beim Austausch bleiben im Dialog stehen, die exe bleibt.
    #[test]
    fn swap_error_stays_in_dialog() {
        let (mut app, _g, dir) = setup("swaperr");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), true);
        settle(&mut app);
        g.set(&format!("/dl/v99.0.1/{}", crate::update::testgitea::zip_name("99.0.1")), b"kein Zip".to_vec());
        app.update_install();
        settle(&mut app);
        let offer = app.update.offer.as_ref().expect("Dialog bleibt");
        assert!(offer.error.is_some() && !offer.installed);
        assert_eq!(std::fs::read(&app.update.exe).unwrap(), b"MZ alt");
        app.update_restart();
        assert!(started().is_empty() && !app.quit_confirmed);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Zentral verteilt: nie von selbst suchen, von Hand nur melden. Kein Angebot, nichts geladen oder getauscht.
    #[test]
    fn managed_only_reports() {
        let (mut app, _g, dir) = setup("managed");
        std::fs::write(app.update.exe.parent().unwrap().join(crate::edition::MANAGED_MARKER), b"").unwrap();
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        app.set_cfg(CHECK_KEY, "1");
        app.check_for_update_access(Some(g.access(TOKEN)), &public_of(&k), false);
        assert!(app.update.check.is_none(), "nie von selbst");
        app.check_for_update_access(Some(g.access(TOKEN)), &public_of(&k), true);
        settle(&mut app);
        assert_eq!(app.update.last_message.take(), Some(managed_text("99.0.1")));
        assert!(app.update.offer.is_none() && started().is_empty() && !app.quit_confirmed);
        assert!(!g.requests().iter().any(|r| r.contains(".msi") || r.contains(".zip")), "{:?}", g.requests());
        assert_eq!(std::fs::read(&app.update.exe).unwrap(), b"MZ alt", "exe bleibt");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Anmeldung, Sperre und Datenbankwechsel werfen alle Dialoge weg. Das Angebot kommt zurück,
    /// sobald das Hauptfenster wieder bedienbar ist, nicht schon am Sperr- oder Anmeldebildschirm.
    #[test]
    fn offer_dialog_comes_back_after_lock() {
        let (mut app, _g, dir) = setup("reopen");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        let ctx = app.ctx.clone();
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), false);
        settle(&mut app);
        assert_eq!(app.new_dialogs.len(), 1, "Dialog offen");
        // Sperren: Dialog weg, am Sperrbildschirm kein neuer
        app.lock();
        assert!(app.new_dialogs.is_empty() && app.dialogs.is_empty());
        app.poll_update(&ctx);
        assert!(app.new_dialogs.is_empty(), "nicht am Sperrbildschirm");
        assert!(app.unlock(&crate::dbfile::file::Login { password: crate::testutil::PASSWORD.into(), keyfile: None, ..Default::default() }));
        app.poll_update(&ctx);
        assert_eq!(app.new_dialogs.len(), 1, "nach dem Entsperren wieder da");
        app.poll_update(&ctx);
        assert_eq!(app.new_dialogs.len(), 1, "nur einmal");
        // Wie beim Anmelden: Dialoge weg, solange der Anmeldebildschirm steht kein neuer
        app.new_dialogs.clear();
        app.login = Some(crate::app::LoginState { index: 0, user: "admin".into(), keyfile: String::new(), password: String::new(), error: None, remember: false, auto: false, ..Default::default() });
        app.poll_update(&ctx);
        assert!(app.new_dialogs.is_empty(), "nicht am Anmeldebildschirm");
        app.login = None;
        app.poll_update(&ctx);
        assert_eq!(app.new_dialogs.len(), 1, "nach der Anmeldung wieder da");
        assert_eq!(app.update.offer.as_ref().unwrap().found.manifest.version, "99.0.1");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Die Frage nach dem Neustart geht beim Sperren nicht verloren.
    #[test]
    fn restart_question_comes_back_after_lock() {
        let (mut app, _g, dir) = setup("reopenrestart");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        let ctx = app.ctx.clone();
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), true);
        settle(&mut app);
        app.update_install();
        settle(&mut app);
        assert!(app.update.offer.as_ref().is_some_and(|o| o.installed));
        app.lock();
        app.poll_update(&ctx);
        assert!(app.new_dialogs.is_empty());
        assert!(app.unlock(&crate::dbfile::file::Login { password: crate::testutil::PASSWORD.into(), keyfile: None, ..Default::default() }));
        app.poll_update(&ctx);
        assert_eq!(app.new_dialogs.len(), 1, "Frage wieder da");
        assert!(app.update.offer.as_ref().is_some_and(|o| o.installed && o.error.is_none()));
        app.update_restart();
        assert_eq!(started().len(), 1);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Eine zweite Prüfung ersetzt kein Angebot, das gerade lädt oder schon installiert ist, und
    /// bietet eine schon installierte Version nicht noch einmal an.
    #[test]
    fn busy_or_installed_offer_is_not_replaced() {
        let (mut app, _g, dir) = setup("noreplace");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), true);
        settle(&mut app);
        // Lädt gerade (Kanal hält der Test): ein neues Angebot ersetzt es nicht
        let (_tx, rx) = std::sync::mpsc::channel();
        let first = app.update.offer.as_ref().unwrap().id;
        app.update.offer.as_mut().unwrap().work = Some(rx);
        let other = app.update.offer.as_ref().unwrap().found.clone();
        app.open_offer(other, g.access(TOKEN), public_of(&k));
        assert_eq!(app.update.offer.as_ref().map(|o| (o.id, o.busy())), Some((first, true)));
        app.update.offer.as_mut().unwrap().work = None;
        // Installiert: die nächste Prüfung meldet das, statt neu anzubieten
        app.update_install();
        settle(&mut app);
        let id = app.update.offer.as_ref().unwrap().id;
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), true);
        settle(&mut app);
        assert_eq!(app.update.offer.as_ref().map(|o| (o.id, o.installed)), Some((id, true)));
        assert_eq!(app.update.last_message.as_deref(), Some("Version 99.0.1 ist installiert und gilt nach dem nächsten Start."));
        // Auch nach "Beim nächsten Start" (Angebot zu) kein zweites Angebot derselben Version
        app.update.offer = None;
        app.update.last_message = None;
        app.check_for_update_with(g.access(TOKEN), &public_of(&k), true);
        settle(&mut app);
        assert!(app.update.offer.is_none());
        assert_eq!(app.update.last_message.as_deref(), Some("Version 99.0.1 ist installiert und gilt nach dem nächsten Start."));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Englische Hinweise zum Beenden.
    #[test]
    fn english_close_texts() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        struct German;
        impl Drop for German {
            fn drop(&mut self) {
                crate::i18n::set_lang(crate::i18n::Lang::De);
            }
        }
        let _german = German;
        crate::i18n::set_lang(crate::i18n::Lang::En);
        assert_eq!(managed_text("99.0.1"), "Version 99.0.1 is available. This installation is managed centrally, so the update comes from IT and not through Remoteject.");
        assert_eq!(restart_question(2), "Update installed. Restart now? 2 open connections will be disconnected.");
    }

    /// Datenbank auf einem Server: das Update kommt von dort, Gitea wird nicht gefragt. Liegt dort nichts Neueres,
    /// ist alles aktuell, und abgeschaltet fragt es niemanden.
    #[test]
    fn server_database_updates_from_its_server() {
        use crate::saving::tests::online;
        let (mut app, srv, _g) = online();
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ von Gitea");
        let web = update::web_url(&g.api());
        app.set_cfg(URL_KEY, &web);
        let dir = srv.dir.join("client");
        std::fs::create_dir_all(&dir).unwrap();
        let publish = |version: &str| {
            let (exe, msi) = (b"MZ vom Server".to_vec(), b"MSI vom Server".to_vec());
            std::fs::write(dir.join(update::rdpm_client::EXE), &exe).unwrap();
            std::fs::write(dir.join("Remoteject-system.msi"), &msi).unwrap();
            std::fs::write(dir.join("update.json"), serde_json::to_vec(&update::sign(&exe, &msi, &k, version)).unwrap()).unwrap();
        };
        app.check_for_update_key(&public_of(&k), true);
        settle(&mut app);
        assert_eq!(app.update.last_message.take(), Some(up_to_date_text()), "nichts beigelegt");
        publish(update::OWN_VERSION);
        app.check_for_update_key(&public_of(&k), true);
        settle(&mut app);
        assert_eq!(app.update.last_message.take(), Some(up_to_date_text()));
        // Fremd signiert: abgelehnt
        app.check_for_update_key(&public_of(&key()), true);
        settle(&mut app);
        assert!(app.update.last_message.take().unwrap().contains("Signatur"));
        // Neuer als dieses Programm; die Grenze aus der Serverliste gilt weiter, hier ohne Liste
        publish("99.0.1");
        app.db_reg.list.clear();
        let prog = srv.dir.join("prog");
        std::fs::create_dir_all(&prog).unwrap();
        app.update.exe = prog.join("Remoteject.exe");
        std::fs::write(&app.update.exe, b"MZ alt").unwrap();
        app.check_for_update_key(&public_of(&k), false);
        settle(&mut app);
        assert!(app.update.offer.is_some(), "{:?}", app.update.last_message);
        app.update_install();
        settle(&mut app);
        assert!(app.update.offer.as_ref().is_some_and(|o| o.installed && o.error.is_none()));
        assert_eq!(std::fs::read(&app.update.exe).unwrap(), b"MZ vom Server");
        app.update.offer = None;
        // Automatisch je Server einmal
        app.auto_update_check();
        assert_eq!(app.update.asked.len(), 1);
        settle(&mut app);
        app.auto_update_check();
        assert!(app.update.check.is_none(), "schon gefragt");
        // Vom Administrator abgeschaltet
        app.update.last_message = None;
        app.db.file().unwrap().set_db_settings(&[(crate::dbreg::UPDATES_KEY, "0".into())]).unwrap();
        app.check_for_update_key(&public_of(&k), false);
        assert!(app.update.check.is_none() && app.update.last_message.is_none());
        app.check_for_update_key(&public_of(&k), true);
        assert_eq!(app.update.last_message.as_deref(), Some(update_service_off()));
        assert!(g.requests().is_empty(), "{:?}", g.requests());
    }

    /// Ohne Server (Datei, oder gar keine Datenbank offen) kommt alles weiter von Gitea, der Schalter in der
    /// Datenbank zählt dann nicht.
    #[test]
    fn local_database_updates_from_gitea() {
        let (mut app, _g, dir) = setup("lokal");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        app.set_cfg(URL_KEY, &update::web_url(&g.api()));
        app.db.file().unwrap().set_db_settings(&[(crate::dbreg::UPDATES_KEY, "0".into())]).unwrap();
        app.set_cfg(PASS_KEY, &update::seal_pass(TOKEN).unwrap());
        for step in ["Datei", "ohne Datenbank"] {
            app.check_for_update_key(&public_of(&k), false);
            settle(&mut app);
            assert!(app.update.offer.take().is_some_and(|o| o.found.server.is_none()), "{step}");
            app.close_db();
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ein Server, der noch keine Updates ausliefert: wie bisher von Gitea.
    #[test]
    fn older_server_falls_back_to_gitea() {
        let (mut app, _g, dir) = setup("alter-server");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, "99.0.1", b"MZ neu");
        app.start_check(Some(update::ServerFiles::new(|_| Ok(None))), Some(g.access(TOKEN)), &public_of(&k), true);
        settle(&mut app);
        assert!(app.update.offer.as_ref().is_some_and(|o| o.found.server.is_none()));
        app.update.offer = None;
        // Nicht erreichbar ist nicht zu alt
        app.start_check(Some(update::ServerFiles::new(|_| Err("weg".into()))), Some(g.access(TOKEN)), &public_of(&k), true);
        settle(&mut app);
        assert!(app.update.offer.is_none() && app.update.last_message.as_deref() == Some("weg"));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Programme von Windows kommen aus dem Systemordner, nicht über PATH oder den Ordner der eigenen exe.
    #[test]
    fn programs_from_system_folder() {
        let p = crate::winutil::system_file("msra.exe");
        let s = p.display().to_string().to_lowercase();
        assert!(p.is_absolute() && s.ends_with("\\system32\\msra.exe"), "{s}");
        assert!(p.is_file(), "{s}");
    }

    /// Automatisch bei jedem Start, solange eingeschaltet, auch direkt nach einer Prüfung.
    #[test]
    fn automatic_check_on_every_start_when_on() {
        let (mut app, _g, dir) = setup("due");
        let k = key();
        let g = FakeGitea::start();
        g.publish(&k, update::OWN_VERSION, b"MZ gleich");
        let access = Some(g.access(TOKEN));
        let run = |app: &mut App| {
            app.check_for_update_access(access.clone(), &public_of(&k), false);
            let started = app.update.check.is_some();
            settle(app);
            started
        };
        app.set_cfg(CHECK_KEY, "0");
        assert!(!run(&mut app), "ausgeschaltet");
        app.set_cfg(CHECK_KEY, "1");
        assert!(run(&mut app), "an, nie geprüft");
        assert!(saved_last(&dir).is_some());
        assert!(run(&mut app), "eben geprüft, beim nächsten Start trotzdem wieder");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// Neu gestartet wird erst, wenn alles gespeichert ist; scheitert das, gar nicht.
    #[test]
    fn restart_waits_for_saving() {
        use crate::saving::tests::{hold, online};
        let (mut app, mut srv, _g) = online();
        STARTED.with(|s| s.borrow_mut().clear());
        assert_eq!(app.update.restart as usize, UpdateState::default().restart as usize);
        let save = |app: &mut App| {
            app.save_later("Eins", |app| Ok(app.save_conn(crate::app::tests::named("Eins"))), |app, r| {
                app.saved_ok(r);
            });
        };
        demo(&mut app);
        app.update.offer.as_mut().unwrap().installed = true;
        app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
        save(&mut app);
        app.update_restart();
        crate::testutil::settle(&mut app);
        app.pump_saves();
        assert!(started().is_empty() && !app.quit_confirmed && app.update.offer.is_some());
        srv.restart();
        app.close_db();
        crate::app::tests::server_login(&mut app, 0, false);
        let go = hold(&app, true);
        save(&mut app);
        app.update_restart();
        app.pump_saves();
        assert!(started().is_empty(), "wartet");
        drop(go);
        crate::testutil::settle(&mut app);
        assert!(started().len() == 1 && app.quit_confirmed);
    }
}
