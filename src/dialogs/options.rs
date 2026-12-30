//! Optionen > Einstellungen: links die Seiten, rechts die gewählte (Aufbau aus `frameject::settings`). Auf jeder
//! Seite steht, ob sie für diesen PC oder das eigene Konto gilt. Was für alle in der Datenbank gilt, steht in `dbsettings`.

use crate::app::{App, DialogView};
use crate::dialogs::rdp_personal_ui::{block_editor, BlockState};
use crate::dialogs::quick_connect::{QC_CRED_ASK, QC_CRED_NONE, QC_SETTING_ASK, QC_SETTING_NONE, QC_TYPE_ASK};
use crate::dialogs::update as upd;
use crate::edition::{RELEASES_AT, UPDATE_EDITABLE};
use crate::i18n::{t, tf, tk};
use crate::icons::Glyph;
use crate::model::*;
use crate::rdp_personal::{LookVals, RdpDefault, SoundVals, WindowVals};
use crate::ui_util;
use egui::{vec2, Color32, RichText, Ui};
use frameject::settings::{self as frame, Button, Shown};
use std::collections::HashMap;

type Cfg = HashMap<String, String>;

/// Seiten in der Reihenfolge des Baums (wie `PAGES`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    General,
    Start,
    LiveUpdate,
    Backup,
    Security,
    Connections,
    Tree,
    Tabs,
    QuickConnect,
    Rdp,
    Programs,
    RustDesk,
    RemoteHelp,
    Screenshot,
}

/// Seite, Symbol, Unterseite, Titel auf Deutsch und Englisch.
const PAGES: [(Page, Glyph, bool, &str, &str); 14] = [
    (Page::General, Glyph::Wrench, false, "Allgemein", "General"),
    (Page::Start, Glyph::Overview, true, "Start", "Start"),
    (Page::LiveUpdate, Glyph::Refresh, true, "LiveUpdate", "LiveUpdate"),
    (Page::Backup, Glyph::Drive, true, "Sicherung", "Backup"),
    (Page::Security, Glyph::Lock, false, "Sicherheit", "Security"),
    (Page::Connections, Glyph::Connect, false, "Verbindungen", "Connections"),
    (Page::Tree, Glyph::TowerNet, true, "Verbindungsbaum", "Connection tree"),
    (Page::Tabs, Glyph::TabSwap, true, "Tabs", "Tabs"),
    (Page::QuickConnect, Glyph::Search, true, "Quick Connect", "Quick Connect"),
    (Page::Rdp, Glyph::Monitor, true, "Meine RDP-Anzeige", "My RDP display"),
    (Page::Programs, Glyph::AppWindow, false, "Programme", "Programs"),
    (Page::RustDesk, Glyph::RustDesk, true, "RustDesk", "RustDesk"),
    (Page::RemoteHelp, Glyph::RemoteHelp, true, "Remotehilfe", "Remote help"),
    (Page::Screenshot, Glyph::Camera, false, "Screenshot", "Screenshot"),
];

/// Optionen > Einstellungen
pub fn open(app: &mut App) {
    // Testschalter für Bildschirmfotos: REMOTEJECT_OPTIONS_TAB=0..13, dazu ein Suchtext
    let page = std::env::var("REMOTEJECT_OPTIONS_TAB").ok().and_then(|v| v.parse::<usize>().ok()).and_then(|i| PAGES.get(i)).map_or(Page::General, |p| p.0);
    let mut dlg = new_dlg(app, page);
    if app.screenshot.is_some() {
        dlg.search = std::env::var("REMOTEJECT_OPTIONS_SEARCH").unwrap_or_default();
    }
    app.open_dialog(Box::new(dlg));
}

/// Einstellungen auf einer bestimmten Seite
pub fn open_page(app: &mut App, page: Page) {
    let dlg = new_dlg(app, page);
    app.open_dialog(Box::new(dlg));
}

/// Adresse der eingebauten Releases, wie sie im Browser steht; leer ohne eingebauten Zugang.
fn builtin_url() -> String {
    crate::update::builtin().map(|(repo, _)| crate::update::web_url(repo)).unwrap_or_default()
}

fn new_dlg(app: &App, page: Page) -> OptionsDlg {
    let cfg = app.cfg.clone();
    let url = get(&cfg, upd::URL_KEY);
    OptionsDlg {
        page: page as usize,
        search: String::new(),
        upd_url: if url.is_empty() { builtin_url() } else { url },
        upd_pass: crate::update::plain_pass(&get(&cfg, upd::PASS_KEY)),
        managed: app.update.exe.parent().is_some_and(crate::update::managed),
        orig: cfg.clone(),
        cfg,
        assoc_ok: crate::winutil::rdpm_association_ok(),
        personal: PersonalState::from_default(&app.prefs.rdp_default),
        orig_personal: app.prefs.rdp_default.clone(),
        programs: Programs::load(app),
        orig_programs: Programs::load(app),
        rustdesk: app.prefs.rustdesk.clone().unwrap_or_default(),
        orig_rustdesk: app.prefs.rustdesk.clone().unwrap_or_default(),
        rd_test: None,
        rd_result: None,
        help: app.prefs.remotehelp.clone().unwrap_or_default(),
        orig_help: app.prefs.remotehelp.clone().unwrap_or_default(),
        help_test: None,
        help_result: None,
    }
}

/// Seite Programme: Pfade dieses PCs
#[derive(Clone, PartialEq)]
struct Programs {
    putty: PuttyConfig,
    vnc: VncConfig,
}

impl Programs {
    fn load(app: &App) -> Self {
        Programs { putty: app.db.get_config(Protocol::Putty), vnc: app.db.get_config(Protocol::Vnc) }
    }
}

/// Persönlicher Standard der RDP-Anzeige in Bearbeitung. Die Werte bleiben je Block auch bei
/// "wie Verbindung" erhalten, so beginnt "persönlich" mit dem zuletzt gewählten Wert.
struct PersonalState {
    window: (BlockState, WindowVals),
    look: (BlockState, LookVals),
    sound: (BlockState, SoundVals),
}

impl PersonalState {
    fn from_default(d: &RdpDefault) -> Self {
        let base = RdpSettings::default();
        PersonalState {
            window: d.window.clone().map_or_else(|| (BlockState::Connection, WindowVals::from_settings(&base)), |v| (BlockState::Own, v)),
            look: d.look.clone().map_or_else(|| (BlockState::Connection, LookVals::from_settings(&base)), |v| (BlockState::Own, v)),
            sound: d.sound.clone().map_or_else(|| (BlockState::Connection, SoundVals::from_settings(&base)), |v| (BlockState::Own, v)),
        }
    }

    fn to_default(&self) -> RdpDefault {
        let own = |s: BlockState| s == BlockState::Own;
        RdpDefault {
            window: own(self.window.0).then(|| self.window.1.clone()),
            look: own(self.look.0).then(|| self.look.1.clone()),
            sound: own(self.sound.0).then(|| self.sound.1.clone()),
        }
    }
}

struct OptionsDlg {
    cfg: Cfg,
    orig: Cfg,
    page: usize,
    search: String,
    /// Adresse der Releases, wie sie im Feld steht (die eingebaute wird leer gespeichert), und das
    /// Passwort dazu im Klartext
    upd_url: String,
    upd_pass: zeroize::Zeroizing<String>,
    /// Mit der system.msi installiert
    managed: bool,
    assoc_ok: bool,
    personal: PersonalState,
    /// Stand beim Öffnen: nur was der Dialog selbst ändert, wird geschrieben
    orig_personal: RdpDefault,
    programs: Programs,
    orig_programs: Programs,
    /// Zugang zum RustDesk-Server (nur dieses Konto), laufender Test und sein Ergebnis
    rustdesk: crate::rustdesk::Account,
    orig_rustdesk: crate::rustdesk::Account,
    rd_test: Option<std::sync::mpsc::Receiver<crate::rustdesk::Fetched>>,
    rd_result: Option<Result<String, String>>,
    /// AD-Konto für die Remotehilfe (nur dieses Konto), laufender Test und sein Ergebnis
    help: crate::remotehelp::Account,
    orig_help: crate::remotehelp::Account,
    help_test: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    help_result: Option<Result<String, String>>,
}

// ---- Helfer für die lokale Kopie ---------------------------------------------------

fn get(cfg: &Cfg, k: &str) -> String {
    cfg.get(k).cloned().unwrap_or_default()
}

fn getb(cfg: &Cfg, k: &str) -> bool {
    cfg.get(k).map(|v| v.eq_ignore_ascii_case("true")).unwrap_or(false)
}

fn geti(cfg: &Cfg, k: &str, d: i64) -> i64 {
    cfg.get(k).and_then(|v| v.trim().parse().ok()).unwrap_or(d)
}

fn setb(cfg: &mut Cfg, k: &str, v: bool) {
    cfg.insert(k.into(), if v { "True" } else { "False" }.into());
}

/// Haken "Bei jedem Start nach Updates suchen": `UpdateCheck` "0" = aus, sonst an, auch wenn er fehlt.
/// Steht je PC in `databases.json` (`dbreg::GLOBAL_KEYS`).
fn update_check_on(cfg: &Cfg) -> bool {
    cfg.get(crate::dialogs::update::CHECK_KEY).is_none_or(|v| v.trim() != "0")
}

fn set_update_check(cfg: &mut Cfg, on: bool) {
    cfg.insert(crate::dialogs::update::CHECK_KEY.into(), if on { "1" } else { "0" }.into());
}

/// Nur schreiben, was anders ist: fehlende Schlüssel bleiben sonst nicht fehlend.
fn put(cfg: &mut Cfg, k: &str, v: String) {
    if get(cfg, k) != v {
        cfg.insert(k.into(), v);
    }
}

fn spin(ui: &mut Ui, cfg: &mut Cfg, key: &str, min: i64, max: i64, def: i64, width: f32, enabled: bool) {
    let mut v = geti(cfg, key, def).clamp(min, max);
    let before = v;
    ui.add_enabled_ui(enabled, |ui| {
        ui.add_sized([width, 20.0], egui::DragValue::new(&mut v).range(min..=max).speed(0.2));
    });
    if v != before {
        cfg.insert(key.into(), v.to_string());
    }
}

/// Combo auf einen Schlüssel der lokalen Kopie; Vergleich ohne Groß/Klein.
fn cfg_combo(ui: &mut Ui, cfg: &mut Cfg, key: &str, width: f32, options: &[(String, String)], enabled: bool) -> bool {
    let raw = get(cfg, key);
    let mut cur = options.iter().find(|(v, _)| v.eq_ignore_ascii_case(&raw)).map(|(v, _)| v.clone()).unwrap_or(raw);
    let mut changed = false;
    ui.add_enabled_ui(enabled, |ui| {
        if ui_util::combo(ui, ("opt_combo", key), width, &mut cur, options) {
            changed = true;
        }
    });
    if changed {
        cfg.insert(key.into(), cur);
    }
    changed
}

fn opts(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

/// Kleine "..."-Schaltfläche.
fn dots(ui: &mut Ui, enabled: bool) -> bool {
    ui.add_enabled(enabled, egui::Button::new("...").min_size(vec2(26.0, 20.0))).clicked()
}

fn green(dark: bool) -> Color32 {
    if dark { Color32::from_rgb(110, 200, 110) } else { Color32::from_rgb(0, 128, 0) }
}

/// Für wen eine Einstellung gilt.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Scope {
    /// `databases.json` oder Windows
    Pc,
    /// Lokale Datei der Datenbank auf diesem PC
    PcDb,
    Account,
}

impl Scope {
    fn text(self) -> &'static str {
        match self {
            Scope::Pc => t("Gilt für diesen PC.", "Applies to this PC."),
            Scope::PcDb => t("Gilt auf diesem PC für diese Datenbank.", "Applies on this PC to this database."),
            Scope::Account => t("Gilt für dein Konto, auf jedem PC.", "Applies to your account, on every PC."),
        }
    }
}

/// Entscheidet Zeile für Zeile, was zu sehen ist: alles auf der gewählten Seite, bei einer Suche die Treffer
/// aller Seiten. Überschriften kommen erst mit der ersten Zeile darunter, leere gibt es deshalb nicht.
pub(crate) struct Sheet<'a> {
    shown: Shown<'a>,
    /// Seiten, wie sie bei einem Treffer heißen
    paths: Vec<String>,
    page: usize,
    path: String,
    section: &'static str,
    heading: Option<String>,
    /// Geltungsbereich der ganzen Seite (über der Überschrift) und eines Abschnitts (darunter)
    page_scope: Option<Scope>,
    scope: Option<Scope>,
    pub found: bool,
}

impl<'a> Sheet<'a> {
    fn new(shown: Shown<'a>) -> Self {
        Self::with(shown, with_pages(|pages| (0..pages.len()).map(|i| frame::path(pages, i)).collect()))
    }

    pub fn with(shown: Shown<'a>, paths: Vec<String>) -> Self {
        Sheet { shown, paths, page: 0, path: String::new(), section: "", heading: None, page_scope: None, scope: None, found: false }
    }

    fn page(&mut self, page: Page, scope: Option<Scope>) {
        self.at(page as usize, scope);
    }

    pub fn at(&mut self, page: usize, scope: Option<Scope>) {
        (self.page, self.section) = (page, "");
        self.path = self.paths[page].clone();
        (self.page_scope, self.scope) = (scope, None);
        self.heading = matches!(self.shown, Shown::Search(_)).then(|| self.path.clone());
    }

    pub fn section(&mut self, title: &'static str, scope: Option<Scope>) {
        self.section = title;
        if matches!(self.shown, Shown::Page(_)) {
            (self.heading, self.scope) = (Some(title.to_string()), scope);
        }
    }

    /// Kommt diese Zeile? `label` ist, wonach gesucht werden kann.
    pub fn row(&mut self, ui: &mut Ui, label: &str) -> bool {
        let on = match self.shown {
            Shown::Page(i) => i == self.page,
            Shown::Search(q) => [label, self.section, &self.path].iter().any(|t| t.to_lowercase().contains(q)),
        };
        if on {
            self.found = true;
            let searching = matches!(self.shown, Shown::Search(_));
            if let Some(s) = self.page_scope.take().filter(|_| !searching) {
                hint(ui, s.text());
            }
            if let Some(h) = self.heading.take() {
                frame::section(ui, &h);
            }
            if let Some(s) = self.scope.take().filter(|_| !searching) {
                hint(ui, s.text());
            }
        }
        on
    }

    fn check(&mut self, ui: &mut Ui, cfg: &mut Cfg, key: &str, label: &str) {
        if self.row(ui, label) {
            let mut v = getb(cfg, key);
            if ui.checkbox(&mut v, label).changed() {
                setb(cfg, key, v);
            }
        }
    }

    fn combo(&mut self, ui: &mut Ui, cfg: &mut Cfg, key: &str, label: &str, options: &[(String, String)], enabled: bool) -> bool {
        let mut changed = false;
        if self.row(ui, label) {
            field(ui, label, |ui| changed = cfg_combo(ui, cfg, key, 240.0, options, enabled));
        }
        changed
    }

    /// Zahl mit Einheit dahinter.
    fn number(&mut self, ui: &mut Ui, cfg: &mut Cfg, key: &str, label: &str, range: std::ops::RangeInclusive<i64>, default: i64, unit: &str) {
        if self.row(ui, label) {
            field(ui, label, |ui| {
                spin(ui, cfg, key, *range.start(), *range.end(), default, 70.0, true);
                ui.label(unit);
            });
        }
    }
}

fn with_pages<R>(f: impl FnOnce(&[frame::Page]) -> R) -> R {
    let list: Vec<frame::Page> = PAGES.iter().map(|(_, icon, child, de, en)| frame::Page { title: t(de, en), icon, child: *child }).collect();
    f(&list)
}

pub(crate) fn hint(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).color(ui.visuals().weak_text_color()));
}

/// Beschriftung links, Feld rechts daneben, bei wenig Platz darunter.
pub(crate) fn field(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    const LABEL_W: f32 = 210.0;
    let text = format!("{label}:");
    if ui.available_width() < LABEL_W + 200.0 {
        ui.label(text);
        ui.horizontal(add);
        return;
    }
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(LABEL_W, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_W);
            ui.add(egui::Label::new(text).wrap());
        });
        add(ui)
    });
}

const SIZE: egui::Vec2 = vec2(900.0, 560.0);
const MIN_SIZE: egui::Vec2 = vec2(520.0, 340.0);
/// Größe des Fensters je PC, `Breite:Höhe`
const SIZE_KEY: &str = "SettingsSize";
const TREE_KEY: &str = "SettingsTree";

impl DialogView for OptionsDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut open = true;
        let mut button = None;
        self.poll_rustdesk();
        let mut page = self.page;
        let mut search = std::mem::take(&mut self.search);
        let win = ui_util::SizedWindow { id: "options_dlg", key: SIZE_KEY, icon: Glyph::Wrench, title: t("Einstellungen", "Settings"), size: SIZE, min: MIN_SIZE };
        win.show(ctx, app, &mut open, |ui, size, app| {
            // Strg+S im obersten Dialog wie in den anderen Dialogen
            let top = ui.memory(|m| m.top_modal_layer()).is_none_or(|l| l == ui.layer_id());
            let key = top && ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::S));
            let mut width = ui_util::tree_width(app, TREE_KEY);
            button = with_pages(|pages| {
                frame::show(ui, size, &mut width, pages, &mut page, Some(&mut search), |_| {}, |ui, shown| {
                    let mut s = Sheet::new(shown);
                    self.content(ui, &mut s, app);
                    if !s.found {
                        frame::nothing_found(ui);
                    }
                })
            });
            ui_util::keep_tree_width(app, TREE_KEY, width);
            button = button.or(key.then_some(Button::Ok));
        });
        (self.page, self.search) = (page, search);
        if matches!(button, Some(Button::Ok | Button::Apply)) {
            self.save(app);
        }
        open && !matches!(button, Some(Button::Ok | Button::Cancel))
    }
}

impl OptionsDlg {
    /// Alle Seiten in der Reihenfolge des Baums.
    fn content(&mut self, ui: &mut Ui, s: &mut Sheet, app: &mut App) {
        self.general(ui, s, app);
        self.live_update(ui, s, app);
        self.backup(ui, s);
        self.security(ui, s);
        self.connections(ui, s, app);
        self.personal_rdp(ui, s, app);
        self.paths(ui, s);
        self.rustdesk(ui, s, app);
        self.remotehelp(ui, s, app);
        self.screenshot(ui, s);
    }

    // ---- Allgemein, Start ------------------------------------------------------
    fn general(&mut self, ui: &mut Ui, s: &mut Sheet, app: &mut App) {
        let cfg = &mut self.cfg;
        s.page(Page::General, None);
        s.section(t("Beenden und Infobereich", "Exit and notification area"), Some(Scope::Account));
        s.check(ui, cfg, "WarningOnClose", t("Warnung vor Beenden", "Warn before exit"));
        s.check(ui, cfg, "UseTrayIcon", t("Symbol im Infobereich anzeigen (Tray Icon)", "Show icon in the notification area (tray icon)"));
        s.check(ui, cfg, "MinimizeToTray", t("In den Infobereich minimieren", "Minimize to the notification area"));
        s.section(t("Dateiverknüpfung", "File association"), Some(Scope::Pc));
        if s.row(ui, "*.rdpm") {
            ui.horizontal_wrapped(|ui| {
                if self.assoc_ok {
                    ui.label(RichText::new(t("Dateien *.rdpm öffnen mit Remoteject", "Files *.rdpm open with Remoteject")).color(green(app.dark())));
                    return;
                }
                ui.label(RichText::new(t("Dateien *.rdpm sind nicht verknüpft.", "Files *.rdpm are not associated.")).color(app.pal.danger));
                if ui_util::icon_button(ui, Glyph::Shield, t("Verknüpfen", "Associate"), true).clicked() {
                    if crate::winutil::register_rdpm_association() {
                        app.log("Info", t("Dateiverknüpfung (*.rdpm) angelegt", "File association (*.rdpm) created"), "Remoteject.RegisterFileAssociation");
                    }
                    self.assoc_ok = crate::winutil::rdpm_association_ok();
                    if !self.assoc_ok {
                        app.error(t("Dateiverknüpfung", "File association"), t("Die Dateiverknüpfung konnte nicht angelegt werden.", "The file association could not be created."));
                    }
                }
            });
        }
        s.section(t("Fenster", "Window"), Some(Scope::Pc));
        let reset = t("Fenster zurücksetzen", "Reset window");
        if s.row(ui, reset) && ui.button(reset).clicked() {
            reset_window(app);
        }

        let cfg = &mut self.cfg;
        s.page(Page::Start, None);
        s.section(t("Nach der Anmeldung", "After signing in"), Some(Scope::Account));
        s.check(ui, cfg, "ShowOverviewOnStart", t("Übersichtsseite anzeigen", "Show overview page"));
        let start = opts(&[("Ask", t("Fragen", "Ask")), ("Yes", t("Ja", "Yes")), ("No", t("Nein", "No"))]);
        s.combo(ui, cfg, "StartOpenConnections", t("Verbindungen wiederherstellen", "Restore connections"), &start, true);
        s.section(t("Verbindungscheck", "Connection check"), Some(Scope::PcDb));
        s.check(ui, cfg, "ShowRequirementsCheck", t("Verbindungscheck beim Start ausführen", "Run connection check on start"));
    }

    // ---- LiveUpdate --------------------------------------------------------------
    /// Bei einer Datenbank auf einem Remoteject-Server kommen Updates von dort, sonst aus den Releases.
    fn live_update(&mut self, ui: &mut Ui, s: &mut Sheet, app: &mut App) {
        s.page(Page::LiveUpdate, Some(Scope::Pc));
        s.section(t("Automatisch suchen", "Automatic check"), None);
        let auto = t("Bei jedem Start nach Updates suchen", "Check for updates on every start");
        if s.row(ui, auto) {
            let mut on = update_check_on(&self.cfg) && !self.managed;
            if ui.add_enabled(!self.managed, egui::Checkbox::new(&mut on, auto)).changed() {
                set_update_check(&mut self.cfg, on);
            }
        }
        let server = app.db.remote().is_some();
        if UPDATE_EDITABLE {
            s.section(t("Adresse der Releases", "Release address"), None);
        }
        if UPDATE_EDITABLE && s.row(ui, t("Adresse Benutzer Passwort Token Update", "address user password token update")) {
            if server {
                hint(ui, t(
                    "Die geöffnete Datenbank liegt auf einem Remoteject-Server, Updates kommen deshalb von dort. Die Adresse hier gilt für Datenbanken ohne Server und solange der Server noch keine Updates ausliefert.",
                    "The open database is on a Remoteject server, so updates come from there. The address here applies to databases without a server and as long as the server does not provide updates yet.",
                ));
                if !app.update_service_on() {
                    hint(ui, upd::update_service_off());
                }
                ui.add_space(4.0);
            }
            let valid = self.upd_url.trim().is_empty() || crate::update::api_url(&self.upd_url).is_some();
            field(ui, &tf("Adresse ({})", "Address ({})", &[RELEASES_AT]), |ui| {
                let mut edit = egui::TextEdit::singleline(&mut self.upd_url).hint_text("https://git.example.com/team/Remoteject/releases").desired_width(ui.available_width() - 4.0);
                if !valid {
                    edit = edit.text_color(app.pal.danger);
                }
                ui.add(edit);
            });
            field(ui, t("Benutzer", "User"), |ui| {
                let mut user = get(&self.cfg, upd::USER_KEY);
                if ui.add(egui::TextEdit::singleline(&mut user).desired_width(220.0)).changed() {
                    self.cfg.insert(upd::USER_KEY.into(), user);
                }
            });
            field(ui, t("Passwort oder Token", "Password or token"), |ui| {
                ui_util::password_edit(ui, &mut self.upd_pass, 220.0, true, None);
            });
            if !valid {
                ui.label(RichText::new(tf("Das ist keine Adresse eines Repos auf {}.", "This is not the address of a repository on {}.", &[RELEASES_AT])).color(app.pal.danger));
            } else if self.upd_url.trim().to_ascii_lowercase().starts_with("http://") && !self.upd_pass.trim().is_empty() {
                ui.label(RichText::new(t("Ohne https läuft das Passwort unverschlüsselt durchs Netz.", "Without https the password travels unencrypted through the network.")).color(app.pal.danger));
            }
            hint(ui, t("Zugang eines Kontos mit Leserecht. Ohne Benutzer gilt das Feld als Token.", "Login of an account with read access. Without a user, the field is used as a token."));
            if crate::update::builtin().is_some() {
                hint(ui, t("Leer gilt die eingebaute Adresse mit ihrem eingebauten Lesezugang.", "If empty, the built-in address with its built-in read access is used."));
            }
            hint(ui, t("Installiert wird nur, was vom Herausgeber signiert ist, egal von welcher Adresse es kommt.", "Only files signed by the publisher are installed, no matter which address they come from."));
        }
        s.section(t("Version", "Version"), None);
        if s.row(ui, t("Jetzt prüfen Installiert Version", "check now installed version")) {
            ui.label(tf("Installiert: Version {}", "Installed: version {}", &[crate::update::OWN_VERSION]));
            if self.managed {
                hint(ui, t("Diese Installation wird zentral verteilt. Updates kommen über die IT und nicht über Remoteject.", "This installation is managed centrally. Updates come from IT and not through Remoteject."));
            }
            let last = app.db_reg.ui.get(upd::LAST_KEY).and_then(|v| v.trim().parse::<i64>().ok()).and_then(|v| chrono::DateTime::from_timestamp(v, 0));
            if let Some(last) = last {
                hint(ui, &tf("Zuletzt geprüft: {}", "Last check: {}", &[&last.with_timezone(&chrono::Local).format(&crate::i18n::date_time_format("%H:%M")).to_string()]));
            }
            ui.horizontal(|ui| {
                let (access, busy) = (self.update_access(), app.update.check.is_some());
                let reason = (!server && access.is_none()).then(|| t("Erst eine gültige Adresse eintragen.", "Enter a valid address first."));
                if ui_util::why(ui_util::icon_button(ui, Glyph::Refresh, t("Jetzt prüfen", "Check now"), (server || access.is_some()) && !busy), reason).clicked() {
                    if server {
                        app.check_for_update(true);
                    } else {
                        app.check_for_update_access(access, crate::update::PUBLIC_KEY_HEX, true);
                    }
                }
                if busy {
                    ui.spinner();
                }
            });
        }
    }

    /// Zugang mit den Werten im Dialog, auch ungespeichert.
    fn update_access(&self) -> Option<crate::update::GitAccess> {
        crate::update::access_with(&self.upd_url, &get(&self.cfg, upd::USER_KEY), &self.upd_pass, crate::update::builtin())
    }

    /// Adresse und Passwort in die Werte übernehmen. Die eingebaute Adresse wird nicht gespeichert, sonst bliebe
    /// eine spätere Fassung an der alten hängen.
    fn store_update(&mut self, app: &mut App) {
        let url = self.upd_url.trim();
        let url = if url == builtin_url() { String::new() } else { url.to_string() };
        put(&mut self.cfg, upd::URL_KEY, url);
        let user = get(&self.cfg, upd::USER_KEY).trim().to_string();
        put(&mut self.cfg, upd::USER_KEY, user);
        // Nur bei einer Änderung: ein Passwort von einem anderen Windows-Konto ist hier nicht lesbar und bliebe
        // sonst nicht stehen
        if *self.upd_pass != *crate::update::plain_pass(&get(&self.cfg, upd::PASS_KEY)) {
            match crate::update::seal_pass(&self.upd_pass) {
                Some(v) => put(&mut self.cfg, upd::PASS_KEY, v),
                None => app.error("LiveUpdate", t("Windows konnte das Passwort nicht verschlüsseln, es ist nicht gespeichert.", "Windows could not encrypt the password, it is not saved.")),
            }
        }
    }

    // ---- Sicherung ---------------------------------------------------------------
    /// Gilt für die aktive Datenbank, beim Beenden sichert jede offene nach ihrer Einstellung.
    fn backup(&mut self, ui: &mut Ui, s: &mut Sheet) {
        let cfg = &mut self.cfg;
        s.page(Page::Backup, Some(Scope::PcDb));
        s.section(t("Automatische Sicherung", "Automatic backup"), None);
        // Aus steht als -1 in der Anzahl
        let mut on = geti(cfg, "AutoBackupFileCount", -1) > -1;
        let label = t("Beim Beenden sichern", "Back up on exit");
        if s.row(ui, label) && ui.checkbox(&mut on, label).changed() {
            cfg.insert("AutoBackupFileCount".into(), if on { "1".into() } else { "-1".into() });
            setb(cfg, "AutoBackup", on);
        }
        let label = t("Anzahl Sicherungen", "Number of backups");
        if s.row(ui, label) {
            field(ui, label, |ui| {
                if on {
                    spin(ui, cfg, "AutoBackupFileCount", 0, 999, 1, 70.0, true);
                } else {
                    ui.add_enabled(false, egui::TextEdit::singleline(&mut String::new()).desired_width(62.0));
                }
                ui.label(t("(0 = unbegrenzt)", "(0 = unlimited)"));
            });
        }
        let label = t("Sicherungspfad", "Backup path");
        if s.row(ui, label) {
            field(ui, label, |ui| {
                let mut p = get(cfg, "AutoBackupPath");
                let w = ui.available_width() - 34.0;
                if ui.add_enabled(on, egui::TextEdit::singleline(&mut p).desired_width(w)).changed() {
                    cfg.insert("AutoBackupPath".into(), p.clone());
                }
                if dots(ui, on) {
                    if let Some(d) = rfd::FileDialog::new().pick_folder() {
                        cfg.insert("AutoBackupPath".into(), d.display().to_string());
                    }
                }
            });
            hint(ui, t("Leer: Ordner Backup im Datenordner. Je Datenbank ein eigener Unterordner.", "Empty: folder Backup in the data folder. One subfolder per database."));
        }
        s.section(t("Logbuch", "Log book"), None);
        s.number(ui, cfg, "LogOverrideTime", t("Einträge aufheben", "Keep entries for"), 0..=3650, 5, t("Tage", "days"));
    }

    // ---- Sicherheit --------------------------------------------------------------
    fn security(&mut self, ui: &mut Ui, s: &mut Sheet) {
        s.page(Page::Security, Some(Scope::Account));
        s.section(t("Sperren", "Lock"), None);
        let label = t("Automatisch sperren nach", "Lock automatically after");
        if s.row(ui, label) {
            ui.horizontal(|ui| {
                let mut idle = getb(&self.cfg, "AutoIdleLock");
                if ui.checkbox(&mut idle, label).changed() {
                    setb(&mut self.cfg, "AutoIdleLock", idle);
                }
                spin(ui, &mut self.cfg, "AutoLockIdleTime", 1, 1440, 1, 70.0, idle);
                ui.label(t("Minuten ohne Eingabe", "minutes without input"));
            });
            // Die Datenbank ist mit dem Konto verschlüsselt, Entsperren verlangt dessen Kennwort
            hint(ui, t("Entsperren verlangt das Kennwort deines Kontos.", "Unlocking requires the password of your account."));
        }
    }

    // ---- Verbindungen, Verbindungsbaum, Tabs, Quick Connect ------------------------
    fn connections(&mut self, ui: &mut Ui, s: &mut Sheet, app: &App) {
        let cfg = &mut self.cfg;
        s.page(Page::Connections, Some(Scope::Account));
        s.section(t("Verhalten", "Behaviour"), None);
        s.check(ui, cfg, "AllowMultiConnections", t("Verbindungen mehrfach starten", "Allow multiple instances of a connection"));
        s.check(ui, cfg, "AllowEditOpenConn", t("Aktive Verbindungen bearbeiten", "Edit active connections"));
        s.check(ui, cfg, "WarnLogoff", t("Warnen bevor ein Benutzer abgemeldet wird", "Warn before logging off a user"));
        s.section(t("Verbinden", "Connect"), None);
        s.number(ui, cfg, "ReconnectTime", t("Wiederverbinden nach", "Reconnect after"), 10..=100, 10, t("Sekunden", "seconds"));
        s.check(ui, cfg, "PingIpv4", t("IPv4 für Ping verwenden", "Use IPv4 for ping"));
        s.section(t("Neue Verbindungen", "New connections"), None);
        let protos: Vec<(String, String)> = Protocol::ALL.iter().map(|p| (p.guid().to_string(), tk(p.label_key()).to_string())).collect();
        s.combo(ui, cfg, "DefaultProtocol", t("Standardverbindungstyp", "Default connection type"), &protos, true);

        s.page(Page::Tree, Some(Scope::Account));
        s.section(t("Anzeige", "Display"), None);
        s.check(ui, cfg, "ShowTargetInTree", t("Verbindungsziel anzeigen", "Show connection target"));
        s.check(ui, cfg, "ShowOverviewInTree", t("Übersichtsseite anzeigen", "Show overview page"));
        s.check(ui, cfg, "RestoreFolderState", t("Ordnerzustand speichern", "Save folder state"));
        let sorts = opts(&[
            ("NoSorting", t("Keine Sortierung", "No sorting")),
            ("ManualSorting", t("Manuelle Sortierung", "Manual sorting")),
            ("AlphabeticSorting", t("Alphabetische Sortierung", "Alphabetic sorting")),
        ]);
        s.combo(ui, cfg, "TreeSortingMode", t("Sortierung der Verbindungen", "Sorting of connections"), &sorts, true);
        s.section(t("Suche", "Search"), None);
        s.check(ui, cfg, "SearchDescription", t("Beschreibung durchsuchen", "Search description"));
        s.check(ui, cfg, "SearchAdditionData", t("Zusatzdaten durchsuchen", "Search additional data"));

        s.page(Page::Tabs, Some(Scope::Account));
        s.section("Tabs", None);
        s.number(ui, cfg, "TabSwapTime", t("Automatischer Tabwechsel alle", "Switch tabs automatically every"), 10..=3600, 30, t("Sekunden", "seconds"));
        let pre = opts(&[
            ("NoPrefix", t("Nichts", "Nothing")),
            ("Folder", t("Ordner", "Folder")),
            ("Credential", t("Anmeldedaten", "Credentials")),
            ("Setting", t("Einstellungen", "Settings")),
        ]);
        s.combo(ui, cfg, "TabNamePrefix", t("Vor dem Namen anzeigen", "Show in front of the name"), &pre, true);

        s.page(Page::QuickConnect, Some(Scope::Account));
        s.section(t("Vorgaben für das Feld in der Toolbar", "Defaults for the field in the toolbar"), None);
        quick_connect(ui, s, cfg, app);
    }

    // ---- Meine RDP-Anzeige ---------------------------------------------------------
    fn personal_rdp(&mut self, ui: &mut Ui, s: &mut Sheet, app: &App) {
        s.page(Page::Rdp, None);
        if !s.row(ui, t("Fenster Auflösung Darstellung Farbtiefe Sound Tastatur Ton Hintergrundbild", "window resolution appearance color depth sound keyboard desktop background")) {
            return;
        }
        ui.label(t(
            "Gilt nur für dein Konto, auf jedem PC, und legt sich beim Verbinden über die Einstellungen der Verbindung. Ausnahmen je Verbindung: Rechtsklick auf die Verbindung > Meine Anzeige für diese Verbindung...",
            "Applies to your account only, on every PC, and is laid over the settings of the connection when connecting. Exceptions per connection: right-click the connection > My display for this connection...",
        ));
        let refusal = app.favorite_refusal();
        if let Some(why) = &refusal {
            ui.label(RichText::new(why).color(app.pal.danger));
        }
        ui.add_space(2.0);
        let p = &mut self.personal;
        block_editor(ui, app, "personal_default", false, &mut p.window, &mut p.look, &mut p.sound, refusal.is_none());
    }

    // ---- Programme -----------------------------------------------------------------
    fn paths(&mut self, ui: &mut Ui, s: &mut Sheet) {
        let p = &mut self.programs;
        s.page(Page::Programs, Some(Scope::PcDb));
        s.section("PuTTY", None);
        if s.row(ui, "putty.exe") {
            exe_picker(ui, &mut p.putty.putty_path);
            hint(ui, t(
                "Nur für Terminal Verbindungen, die auf PuTTY stehen, und als Rückfall, wenn das eingebaute Terminal nicht geht. Leer: putty.exe neben Remoteject.exe, sonst der OpenSSH-Client von Windows (ssh.exe) im Konsolenfenster.",
                "Only for terminal connections set to PuTTY, and as a fallback when the built-in terminal is not available. Empty: putty.exe next to Remoteject.exe, otherwise the Windows OpenSSH client (ssh.exe) in a console window.",
            ));
        }
        s.section("VNC", None);
        if s.row(ui, "TightVNC UltraVNC") {
            caption_link(ui, "TightVNC", "http://www.tightvnc.com/");
            exe_picker(ui, &mut p.vnc.tightvnc_path);
            caption_link(ui, "UltraVNC", "http://www.uvnc.com/");
            exe_picker(ui, &mut p.vnc.ultravnc_path);
            hint(ui, t(
                "Nur für VNC-Verbindungen, die eines dieser Programme benutzen. Der eingebaute Viewer braucht keines. VNC-Verbindungen ohne eigene Einstellung starten TightVNC, wenn hier ein Pfad dazu steht.",
                "Only for VNC connections that use one of these programs. The built-in viewer needs none. VNC connections without their own settings start TightVNC if its path is set here.",
            ));
        }
    }

    // ---- RustDesk -------------------------------------------------------------------
    /// Ergebnis von "Verbindung testen" abholen, auch wenn gerade eine andere Seite zu sehen ist.
    fn poll_rustdesk(&mut self) {
        use std::sync::mpsc::TryRecvError;
        let got = match self.rd_test.as_ref().map(|rx| rx.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => return,
            Some(Ok(r)) => r,
            Some(Err(TryRecvError::Disconnected)) => Err(t("Der Abruf ist abgebrochen.", "The request was aborted.").to_string()),
        };
        self.rd_test = None;
        self.rd_result = Some(got.map(|l| {
            use crate::rustdesk::DEVICE_LIST;
            let (list, ab): (Vec<_>, Vec<_>) = l.books.iter().partition(|b| b.guid == DEVICE_LIST);
            let n: usize = ab.iter().map(|b| b.devices.len()).sum();
            let listed = match list.first() {
                Some(b) => b.devices.len().to_string(),
                None => l.note.unwrap_or_else(|| t("kein Recht", "no permission").into()),
            };
            tf("Verbunden. Adressbücher: {} mit {} Geräten. Geräteliste: {}", "Connected. Address books: {} with {} devices. Device list: {}", &[&ab.len().to_string(), &n.to_string(), &listed])
        }));
    }

    /// Pfad zum Programm (dieser PC) und Zugang zum RustDesk-Server (dieses Konto).
    fn rustdesk(&mut self, ui: &mut Ui, s: &mut Sheet, app: &App) {
        use crate::rustdesk::{api, start};
        s.page(Page::RustDesk, None);
        s.section(t("Programm", "Program"), Some(Scope::PcDb));
        if s.row(ui, t("rustdesk.exe Pfad", "rustdesk.exe path")) {
            caption_link(ui, "RustDesk", "https://rustdesk.com/");
            let mut path = get(&self.cfg, crate::rustdesk::PATH_KEY);
            exe_picker(ui, &mut path);
            put(&mut self.cfg, crate::rustdesk::PATH_KEY, path);
            hint(ui, &tf("Leer: {}", "Empty: {}", &[&crate::rustdesk::default_exe().display().to_string()]));
        }
        s.section(t("Adressbuch vom RustDesk Server Pro", "Address book from the RustDesk Server Pro"), Some(Scope::Account));
        if !s.row(ui, t("Adresse Token Key Kennwort Verbindung testen", "address token key password test connection")) {
            return;
        }
        let (dark, pal) = (app.dark(), app.pal);
        let refusal = app.favorite_refusal();
        if let Some(why) = &refusal {
            ui.label(RichText::new(why).color(pal.danger));
        }
        let a = &mut self.rustdesk;
        let before = a.clone();
        ui.add_enabled_ui(refusal.is_none(), |ui| {
            field(ui, t("Adresse", "Address"), |ui| {
                ui.add(egui::TextEdit::singleline(&mut a.url).hint_text("https://rustdesk.firma.local").desired_width(ui.available_width() - 4.0));
            });
            field(ui, t("Key des Tokens (nicht die Kennung)", "Key of the token (not its ID)"), |ui| {
                let w = ui.available_width() - 4.0;
                ui_util::password_edit(ui, &mut a.token, w, true, None);
            });
            ui.checkbox(&mut a.pass_password, t("Kennwort aus dem Adressbuch an RustDesk mitgeben", "Pass the password from the address book to RustDesk")).on_hover_text(t(
                "Gilt für geteilte Adressbücher mit hinterlegtem Kennwort. Es steht dann kurz in der Befehlszeile von RustDesk. Ohne Haken fragt RustDesk danach.",
                "Applies to shared address books with a stored password. It is then briefly visible in the command line of RustDesk. Without the check mark RustDesk asks for it.",
            ));
            if *a != before {
                // Ein laufender Test gehört zu den alten Werten
                self.rd_test = None;
                self.rd_result = None;
            }
            ui.horizontal(|ui| {
                if ui_util::why(ui_util::icon_button(ui, Glyph::Connect, t("Verbindung testen", "Test connection"), self.rd_test.is_none() && a.complete()), (!a.complete()).then(|| t("Erst alle Felder darüber ausfüllen.", "Fill in all fields above first."))).clicked() {
                    self.rd_result = None;
                    self.rd_test = Some(start(crate::rustdesk::Account { only: None, ..a.clone() }, ui.ctx()));
                }
                match &self.rd_result {
                    _ if self.rd_test.is_some() => {
                        ui.spinner();
                    }
                    Some(Ok(s)) => {
                        ui.add(egui::Label::new(RichText::new(s).color(green(dark))).wrap());
                    }
                    Some(Err(e)) => {
                        ui.add(egui::Label::new(RichText::new(e).color(pal.danger)).wrap());
                    }
                    None => {}
                }
            });
        });
        if api::plain_http(&self.rustdesk.url) {
            ui.label(RichText::new(t("Ohne https laufen Token und Kennwörter unverschlüsselt durchs Netz.", "Without https the token and passwords travel unencrypted through the network.")).color(pal.danger));
        }
        hint(ui, t(
            "Die Geräte stehen dann als eigener Abschnitt im Verbindungsbaum (Ansicht > RustDesk). Der Token braucht nur Adressbuch-Berechtigung: Read-only, für die Geräteliste dazu Geräte: Read-only. Wer Geräte in ein Adressbuch aufnehmen will, braucht dort Read and write. Lesen kann ihn nur dein Konto.",
            "The devices then appear as a section of their own in the connection tree (View > RustDesk). The token only needs address book permission: Read-only, for the device list also devices: Read-only. Adding devices to an address book needs Read and write there. Only your account can see it.",
        ));
    }

    // ---- Remotehilfe ----------------------------------------------------------------
    /// AD-Konto für die Remotehilfe (dieses Konto).
    fn remotehelp(&mut self, ui: &mut Ui, s: &mut Sheet, app: &App) {
        if let Some(r) = self.help_test.as_ref().and_then(|rx| rx.try_recv().ok()) {
            (self.help_test, self.help_result) = (None, Some(r));
        }
        s.page(Page::RemoteHelp, None);
        s.section(t("AD-Konto", "AD account"), Some(Scope::Account));
        if !s.row(ui, t("Benutzer Kennwort Domäne Domänencontroller Active Directory Anmeldung testen", "user password domain controller Active Directory test sign-in")) {
            return;
        }
        let (dark, pal) = (app.dark(), app.pal);
        let refusal = app.favorite_refusal();
        if let Some(why) = &refusal {
            ui.label(RichText::new(why).color(pal.danger));
        }
        let a = &mut self.help;
        let before = a.clone();
        ui.add_enabled_ui(refusal.is_none(), |ui| {
            field(ui, t("Benutzer", "User"), |ui| {
                ui.add(egui::TextEdit::singleline(&mut a.user).hint_text(t("FIRMA\\anna oder anna@firma.local", "COMPANY\\anna or anna@company.local")).desired_width(ui.available_width() - 4.0));
            });
            field(ui, t("Kennwort", "Password"), |ui| {
                let w = ui.available_width() - 4.0;
                ui_util::password_edit(ui, &mut a.password, w, true, None);
            });
            field(ui, t("Domänencontroller", "Domain controller"), |ui| {
                ui.add(egui::TextEdit::singleline(&mut a.server).hint_text(t("leer: selbst suchen", "empty: find automatically")).desired_width(ui.available_width() - 4.0));
            });
            if *a != before {
                // Ein laufender Test gehört zu den alten Werten
                (self.help_test, self.help_result) = (None, None);
            }
            let why = if !a.complete() {
                Some(t("Erst Benutzer und Kennwort eintragen.", "Enter user and password first."))
            } else if app.remotehelp_ou.is_empty() {
                Some(t("Erst muss ein Administrator die OUs eintragen: Optionen > Datenbank-Einstellungen > Remotehilfe.", "An administrator must enter the OUs first: Options > Database settings > Remote help."))
            } else {
                None
            };
            ui.horizontal(|ui| {
                if ui_util::why(ui_util::icon_button(ui, Glyph::Connect, t("Anmeldung testen", "Test sign-in"), self.help_test.is_none() && why.is_none()), why).clicked() {
                    self.help_result = None;
                    let (ou, account) = (app.remotehelp_ou.clone(), a.clone());
                    self.help_test = Some(crate::plugins::spawn(ui.ctx(), move || {
                        let l = crate::remotehelp::ad::list(&ou, &account).map_err(|e| e.text)?;
                        let found = tf("Angemeldet, {} Computer gefunden.", "Signed in, {} computers found.", &[&l.pcs.len().to_string()]);
                        Ok(l.note.map_or(found.clone(), |n| format!("{found}\n{n}")))
                    }));
                }
                match &self.help_result {
                    _ if self.help_test.is_some() => {
                        ui.spinner();
                    }
                    Some(Ok(s)) => {
                        ui.add(egui::Label::new(RichText::new(s).color(green(dark))).wrap());
                    }
                    Some(Err(e)) => {
                        ui.add(egui::Label::new(RichText::new(e).color(pal.danger)).wrap());
                    }
                    None => {}
                }
            });
        });
        hint(ui, t(
            "Nur nötig, wenn dieser PC nicht in der Domäne ist oder dein Windows-Konto das Recht nicht hat, etwa zu Hause über VPN. Leer gilt die Windows-Anmeldung. Remoteject liest damit die Computer aus dem AD, fragt, wer angemeldet ist, und bietet die Remoteunterstützung an. Lesen kann es nur dein Konto.",
            "Only needed if this PC is not in the domain or your Windows account lacks the permission, for example at home via VPN. Empty means the Windows sign-in. Remoteject uses it to read the computers from AD, to ask who is signed in and to offer remote assistance. Only your account can read it.",
        ));
        ui.add_space(4.0);
        hint(ui, t(
            "Domänencontroller: Name oder IP, mehrere mit Komma. Nötig nur, wenn er sich über DNS nicht finden lässt.",
            "Domain controller: name or IP, several separated by commas. Only needed if it cannot be found via DNS.",
        ));
        ui.add_space(4.0);
        hint(ui, t("Lehnt das AD das Konto ab, fragt Remoteject nicht weiter, bis du es hier neu einträgst.", "If AD rejects the account, Remoteject stops asking until you enter it again here."));
    }

    // ---- Screenshot ----------------------------------------------------------------
    fn screenshot(&mut self, ui: &mut Ui, s: &mut Sheet) {
        let cfg = &mut self.cfg;
        s.page(Page::Screenshot, None);
        s.section(t("Zielverzeichnis", "Target folder"), Some(Scope::PcDb));
        if s.row(ui, t("Ordner Pfad", "folder path")) {
            ui.horizontal(|ui| {
                let mut p = get(cfg, "ScreenshotPath");
                let w = ui.available_width() - 34.0;
                if ui.add(egui::TextEdit::singleline(&mut p).desired_width(w)).changed() {
                    cfg.insert("ScreenshotPath".into(), p.clone());
                }
                if dots(ui, true) {
                    let mut dlg = rfd::FileDialog::new();
                    if std::path::Path::new(&p).is_dir() {
                        dlg = dlg.set_directory(&p);
                    }
                    if let Some(d) = dlg.pick_folder() {
                        cfg.insert("ScreenshotPath".into(), d.display().to_string());
                    }
                }
            });
        }
        s.section(t("Dateiname", "File name"), Some(Scope::Account));
        if s.row(ui, t("Platzhalter", "placeholder")) {
            ui.horizontal(|ui| {
                let mut n = get(cfg, "ScreenshotName");
                let w = ui.available_width() - 90.0;
                if ui.add(egui::TextEdit::singleline(&mut n).desired_width(w)).changed() {
                    cfg.insert("ScreenshotName".into(), n.clone());
                }
                ui.menu_button(t("Einfügen", "Insert"), |ui| {
                    for ph in crate::defaults::SCREENSHOT_PLACEHOLDERS {
                        if ui.button(ph).clicked() {
                            let mut v = get(cfg, "ScreenshotName");
                            v.push_str(ph);
                            cfg.insert("ScreenshotName".into(), v);
                            ui.close();
                        }
                    }
                });
            });
            let example = crate::defaults::screenshot_name(&get(cfg, "ScreenshotName"), "W11-PC");
            hint(ui, &format!("{}: {}.png", t("Beispiel", "Example"), example));
        }
    }

    /// Nur Geändertes; beim ersten Fehler ist Schluss.
    fn save_programs(&self, app: &mut App) -> bool {
        let (p, o) = (&self.programs, &self.orig_programs);
        let mut r = Ok(());
        if p.putty != o.putty {
            r = app.db.set_config(Protocol::Putty, &p.putty);
        }
        if r.is_ok() && p.vnc != o.vnc {
            r = app.db.set_config(Protocol::Vnc, &p.vnc);
        }
        app.store_err(r)
    }

    // ---- Speichern ---------------------------------------------------------------
    /// Schreibt nur Geändertes. Danach ist der geschriebene Stand der neue Vergleich, damit "Anwenden" und
    /// später "OK" nichts doppelt schreiben; was scheitert, bleibt als Änderung stehen.
    fn save(&mut self, app: &mut App) {
        self.store_update(app);
        // Automatische Sicherung: AutoBackup folgt der Anzahl
        let on = geti(&self.cfg, "AutoBackupFileCount", -1) > -1;
        setb(&mut self.cfg, "AutoBackup", on);

        let mut changed: Vec<(String, String)> = self
            .cfg
            .iter()
            .filter(|(k, v)| self.orig.get(*k) != Some(*v))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        changed.sort();
        for (k, v) in &changed {
            app.set_cfg(k, v);
        }
        self.orig = self.cfg.clone();
        if changed.iter().any(|(k, _)| k == "LogOverrideTime") {
            app.db.prune_log(app.cfg_i64("LogOverrideTime", 5));
        }
        // Persönliche RDP-Anzeige: nur bei Änderung, ein Fehler (auch die Ablehnung, etwa erst nach
        // dem Öffnen) kommt als Meldung und lässt den Rest des Speicherns stehen
        let mut ok = true;
        let def = self.personal.to_default();
        if def != self.orig_personal {
            match app.set_rdp_default(def.clone()) {
                Ok(()) => self.orig_personal = def,
                Err(e) => {
                    ok = false;
                    app.error(t("Meine RDP-Anzeige", "My RDP display"), &e);
                }
            }
        }
        let mut rd = crate::rustdesk::Account { url: self.rustdesk.url.trim().to_string(), token: self.rustdesk.token.trim().to_string(), ..self.rustdesk.clone() };
        if rd != self.orig_rustdesk {
            // Die Auswahl der Adressbücher kann inzwischen anders sein und gilt nur für denselben Server
            rd.only = app.prefs.rustdesk.as_ref().filter(|a| a.url == rd.url).and_then(|a| a.only.clone());
            // Wer den Zugang zum ersten Mal einträgt, will den Abschnitt auch sehen
            let first = rd.complete() && !self.orig_rustdesk.complete();
            match app.set_rustdesk(rd.clone()) {
                Ok(()) => {
                    if first {
                        app.set_cfg_bool("ShowRustDesk", true);
                    }
                    (self.rustdesk, self.orig_rustdesk) = (rd.clone(), rd);
                }
                Err(e) => {
                    ok = false;
                    app.error("RustDesk", &e);
                }
            }
        }
        let help = crate::remotehelp::Account { user: self.help.user.trim().to_string(), password: self.help.password.clone(), server: self.help.server.trim().to_string() };
        if help != self.orig_help {
            match app.set_remotehelp(help.clone()) {
                Ok(()) => (self.help, self.orig_help) = (help.clone(), help),
                Err(e) => {
                    ok = false;
                    app.error(crate::remotehelp::title(), &e);
                }
            }
        }
        if self.save_programs(app) {
            self.orig_programs = self.programs.clone();
        } else {
            ok = false;
        }
        if ok {
            app.log("Info", t("Einstellungen gespeichert", "Settings saved"), "Remoteject.Options.Save");
        } else {
            app.log("Error", t("Einstellungen nur teilweise gespeichert", "Settings saved only in part"), "Remoteject.Options.Save");
        }
        // Wandernde Optionen in einem Zug ins Konto (danach, damit ein Hinweis stehen bleibt)
        app.flush_account();
    }
}

/// Haken mit "alle [n] Sekunden" dahinter.
pub(crate) fn secs_row(ui: &mut Ui, on: &mut bool, secs: &mut u32, label: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(on, label);
        let on = *on;
        ui.label(t("alle", "every"));
        ui.add_enabled_ui(on, |ui| ui.add_sized([60.0, 20.0], egui::DragValue::new(secs).range(1..=3600).speed(0.2)));
        ui.label(t("Sekunden", "seconds"));
    });
}

/// Pfadfeld mit "..." für eine exe.
fn exe_picker(ui: &mut Ui, value: &mut String) {
    ui.horizontal(|ui| {
        let w = ui.available_width() - 34.0;
        ui.add(egui::TextEdit::singleline(value).desired_width(w));
        if dots(ui, true) {
            let mut dlg = rfd::FileDialog::new().add_filter(t("Programme", "Programs"), &["exe"]);
            if let Some(dir) = std::path::Path::new(value.as_str()).parent().filter(|d| d.is_dir()) {
                dlg = dlg.set_directory(dir);
            }
            if let Some(p) = dlg.pick_file() {
                *value = p.display().to_string();
            }
        }
    });
}

fn caption_link(ui: &mut Ui, text: &str, url: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(text);
        if ui.link("(Download)").on_hover_text(url).clicked() {
            crate::winutil::open_url(url);
        }
    });
}

/// Fenstergröße, Zustand und Breite des Baums wie ab Werk, sofort.
fn reset_window(app: &mut App) {
    app.set_cfg("MainFormSize", "1134:1570");
    app.set_cfg("MainFormState", "Normal");
    app.set_cfg("TreeWidth", "232");
    app.tree_width = 232.0;
    app.ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
    if let Some((pos, size)) = app.host_hwnd.and_then(|h| crate::placement::reset(h, (1570, 1104))) {
        let points = |(x, y): (i32, i32)| vec2(x as f32, y as f32) / app.ctx.pixels_per_point();
        app.ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(points(size)));
        app.ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(points(pos).to_pos2()));
    }
    app.info(t("Fenster zurücksetzen", "Reset window"), t("Fenstergröße und Breite des Verbindungsbaums wurden zurückgesetzt.", "Window size and width of the connection tree have been reset."));
}

/// Vorgaben für Quick Connect.
fn quick_connect(ui: &mut Ui, s: &mut Sheet, cfg: &mut Cfg, app: &App) {
    let mut types: Vec<(String, String)> = vec![(QC_TYPE_ASK.to_string(), t("Fragen", "Ask").to_string())];
    types.extend(Protocol::ALL.iter().map(|p| (p.guid().to_string(), tk(p.label_key()).to_string())));
    if s.combo(ui, cfg, "QuickConnectType", t("Protokoll", "Protocol"), &types, true) {
        // Auswahl passt evtl. nicht mehr zum Protokoll
        let p = Protocol::from_guid(&get(cfg, "QuickConnectType"));
        let set = get(cfg, "QuickConnectSettings");
        if !same_id(&set, QC_SETTING_ASK) && !same_id(&set, QC_SETTING_NONE) && app.profile(&set).map(|x| Some(x.protocol) != p).unwrap_or(true) {
            cfg.insert("QuickConnectSettings".into(), QC_SETTING_NONE.into());
        }
        let c = get(cfg, "QuickConnectCredentials");
        if !same_id(&c, QC_CRED_ASK) && !same_id(&c, QC_CRED_NONE) && app.cred(&c).map(|x| Some(x.protocol) != p).unwrap_or(true) {
            cfg.insert("QuickConnectCredentials".into(), QC_CRED_NONE.into());
        }
    }
    let ty = get(cfg, "QuickConnectType");
    let proto = Protocol::from_guid(&ty);
    let enabled = proto.is_some() || same_id(&ty, QC_TYPE_ASK);

    let mut sets: Vec<(String, String)> = vec![(QC_SETTING_ASK.to_string(), t("Fragen", "Ask").to_string()), (QC_SETTING_NONE.to_string(), t("Keine", "None").to_string())];
    let mut creds: Vec<(String, String)> = vec![(QC_CRED_ASK.to_string(), t("Fragen", "Ask").to_string()), (QC_CRED_NONE.to_string(), t("Keine", "None").to_string())];
    if let Some(p) = proto {
        // Quick Connect liegt in der Wurzel: nur, was dort im Bereich liegt
        sets.extend(app.profile_choices(Some(p), ROOT_FOLDER).into_iter().map(|x| (x.0, x.1)));
        creds.extend(app.cred_choices(Some(p), ROOT_FOLDER).into_iter().map(|x| (x.0, x.1)));
    }
    s.combo(ui, cfg, "QuickConnectSettings", t("Einstellungen", "Settings"), &sets, enabled);
    s.combo(ui, cfg, "QuickConnectCredentials", t("Anmeldedaten", "Credentials"), &creds, enabled);
    let label = t("Markierung", "Label");
    if s.row(ui, label) {
        field(ui, label, |ui| {
            let mut l = get(cfg, "QuickConnectLabel");
            if ui.add(egui::TextEdit::singleline(&mut l).desired_width(232.0)).changed() {
                cfg.insert("QuickConnectLabel".into(), l);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Haken aus: `UpdateCheck = "0"` in `databases.json`, nicht in der Datenbank. Wieder an: `1`.
    #[test]
    fn update_option_saved_globally() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-t4-option-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let mut dlg = new_dlg(&app, Page::Rdp);
        assert!(update_check_on(&dlg.cfg), "fehlt = an");
        set_update_check(&mut dlg.cfg, false);
        dlg.save(&mut app);
        let reg = crate::dbreg::Registry::load(&dir);
        assert_eq!(reg.ui.get("UpdateCheck").map(String::as_str), Some("0"));
        assert_eq!(app.db.get_setting("UpdateCheck"), None, "nicht in der Datenbank");
        let mut dlg = new_dlg(&app, Page::Rdp);
        assert!(!update_check_on(&dlg.cfg));
        set_update_check(&mut dlg.cfg, true);
        dlg.save(&mut app);
        assert_eq!(crate::dbreg::Registry::load(&dir).ui.get("UpdateCheck").map(String::as_str), Some("1"));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Drei wandernde Optionen geändert: Speichern schreibt sie in einem Zug ins Konto, danach
    /// steht nichts mehr aus. Einzelne `set_cfg` schreiben erst mit `flush_account`.
    #[test]
    fn options_save_flushes_once() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-t6-option-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        // Jedes Schreiben versiegelt neu, die Zeile ändert sich also mit jedem Schreibvorgang
        let file = dir.join(crate::testutil::FILE);
        let digest = || -> Vec<Vec<u8>> {
            let c = rusqlite::Connection::open(&file).unwrap();
            let mut st = c.prepare("SELECT data FROM user_prefs ORDER BY user_id").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
        };
        let account = |app: &App| app.db.file().unwrap().own_prefs().options.unwrap_or_default();
        let before = digest();
        app.set_cfg("PingIpv4", "True");
        app.set_cfg("WarnLogoff", "True");
        assert_eq!(digest(), before, "set_cfg allein schreibt nicht ins Konto");
        app.flush_account();
        assert_ne!(digest(), before);
        let before = digest();
        let mut dlg = new_dlg(&app, Page::Rdp);
        for (k, v) in [("WarningOnClose", "True"), ("ShowTargetInTree", "True"), ("TabNamePrefix", "Neu-")] {
            dlg.cfg.insert(k.into(), v.into());
        }
        dlg.save(&mut app);
        assert_ne!(digest(), before, "einmal geschrieben");
        let o = account(&app);
        for (k, v) in [("WarningOnClose", "True"), ("ShowTargetInTree", "True"), ("TabNamePrefix", "Neu-")] {
            assert_eq!(o.get(k).map(String::as_str), Some(v), "{k}");
        }
        assert!(app.account_pending.is_empty() && app.account_due.is_none(), "nichts steht mehr aus");
        let after = digest();
        app.poll_account_flush_at(std::time::Instant::now() + std::time::Duration::from_secs(10));
        assert_eq!(digest(), after, "kein zweites Schreiben");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Accesskit-Knoten der gewählten Seite oder der Treffer einer Suche: (Beschriftung, gesperrt)
    fn page_nodes(dlg: &mut OptionsDlg, app: &mut App, shown: Shown) -> Vec<(String, bool)> {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 700.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| dlg.content(ui, &mut Sheet::new(shown), app));
        out.textures_delta.clear();
        let upd = out.platform_output.accesskit_update.expect("accesskit");
        upd.nodes.iter().filter_map(|(_, n)| n.label().or_else(|| n.value()).map(|l| (l.to_string(), n.is_disabled()))).collect()
    }

    #[test]
    fn options_has_personal_rdp_tab() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-t4-opt-tab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        assert!(PAGES.iter().enumerate().all(|(i, p)| p.0 as usize == i), "Reihenfolge wie in Page");
        assert_eq!(PAGES[Page::Rdp as usize].3, "Meine RDP-Anzeige");
        let mut dlg = new_dlg(&app, Page::Rdp);
        let nodes = page_nodes(&mut dlg, &mut app, Shown::Page(Page::Rdp as usize));
        // je Block "wie Verbindung" und "persönlich", nichts gesperrt
        for label in ["wie Verbindung", "persönlich"] {
            let n: Vec<_> = nodes.iter().filter(|(l, _)| l == label).collect();
            assert_eq!(n.len(), 3, "{label}: ein Umschalter je Block");
            assert!(n.iter().all(|(_, off)| !*off), "{label} bedienbar");
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn personal_tab_saves_default() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-t4-opt-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let mut dlg = new_dlg(&app, Page::Rdp);
        assert_eq!(dlg.personal.window.0, BlockState::Connection, "kein Standard: wie Verbindung");
        let vals = WindowVals { display: RdpDisplay::Tab, resolution: "1920x1200".into(), ..dlg.personal.window.1.clone() };
        dlg.personal.window = (BlockState::Own, vals.clone());
        dlg.save(&mut app);
        assert_eq!(app.prefs.rdp_default.window, Some(vals.clone()));
        assert!(app.prefs.rdp_default.look.is_none() && app.prefs.rdp_default.sound.is_none());
        // zurück auf "wie Verbindung" nimmt den Standard wieder weg
        let mut dlg = new_dlg(&app, Page::Rdp);
        assert_eq!(dlg.personal.window, (BlockState::Own, vals));
        dlg.personal.window.0 = BlockState::Connection;
        dlg.save(&mut app);
        assert!(app.prefs.rdp_default.is_empty());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn personal_tab_disabled_when_refused() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-t4-opt-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = crate::testutil::open_app(&dir);
        const START: &str = "start-kennwort-1";
        app.db.file().unwrap().add_user("leser", "Leser", crate::dbfile::file::Role::Reader, crate::dbfile::file::Required::default(), START).unwrap();
        drop(app);
        let mut app = App::new(&egui::Context::default(), None);
        let l = app.login.as_mut().expect("Anmeldebildschirm");
        l.user = "leser".into();
        l.password = START.into();
        app.login_submit_blocking();
        assert!(app.db_ready());
        let why = app.favorite_refusal().expect("Pflichtwechsel offen");
        let mut dlg = new_dlg(&app, Page::Rdp);
        let nodes = page_nodes(&mut dlg, &mut app, Shown::Page(Page::Rdp as usize));
        assert!(nodes.iter().any(|(l, _)| *l == why), "Grund steht als Hinweis: {nodes:?}");
        for label in ["wie Verbindung", "persönlich"] {
            let n: Vec<_> = nodes.iter().filter(|(l, _)| l == label).collect();
            assert_eq!(n.len(), 3);
            assert!(n.iter().all(|(_, off)| *off), "{label} ausgegraut");
        }
        let msgs = |app: &mut App| -> Vec<String> {
            app.new_dialogs.iter_mut().filter_map(|d| d.as_any().and_then(|a| a.downcast_mut::<crate::app::MsgBox>()).map(|m| m.text.clone())).collect()
        };
        // Unverändert: Speichern meldet nichts
        dlg.save(&mut app);
        assert!(msgs(&mut app).is_empty(), "keine Meldung");
        // Geändert (etwa, weil die Ablehnung erst nach dem Öffnen kam): Standard bleibt, der Grund kommt als Meldung
        dlg.personal.window.0 = BlockState::Own;
        dlg.save(&mut app);
        assert!(app.prefs.rdp_default.is_empty());
        assert_eq!(msgs(&mut app), [why]);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ein anderer PC ändert den Standard, während der Dialog offen ist: Speichern anderer Optionen
    /// lässt den neueren Stand stehen.
    #[test]
    fn save_keeps_newer_default_when_personal_untouched() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-t4-opt-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let mut dlg = new_dlg(&app, Page::Rdp);
        let newer = RdpDefault { window: Some(WindowVals { display: RdpDisplay::Tab, resolution: "1280x1024".into(), ..WindowVals::from_settings(&RdpSettings::default()) }), ..Default::default() };
        app.set_rdp_default(newer.clone()).unwrap();
        dlg.cfg.insert("WarningOnClose".into(), "True".into());
        dlg.save(&mut app);
        assert_eq!(app.prefs.rdp_default, newer, "neuerer Standard bleibt");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_app(name: &str) -> (App, std::path::PathBuf, std::sync::MutexGuard<'static, ()>) {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-einst-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (crate::testutil::open_app(&dir), dir, g)
    }

    /// Jede Seite zeigt etwas, die Suche findet über alle Seiten hinweg und nennt die Seite.
    #[test]
    fn every_page_and_the_search_show_rows() {
        let (mut app, dir, _g) = test_app("seiten");
        let mut dlg = new_dlg(&app, Page::General);
        for (page, .., title, _) in PAGES {
            let nodes = page_nodes(&mut dlg, &mut app, Shown::Page(page as usize));
            assert!(nodes.len() > 2, "{title}: {nodes:?}");
        }
        let has = |nodes: &[(String, bool)], label: &str| nodes.iter().any(|(l, _)| l.contains(label));
        let nodes = page_nodes(&mut dlg, &mut app, Shown::Search("durchsuchen"));
        assert!(has(&nodes, "Verbindungen > Verbindungsbaum") && has(&nodes, "Beschreibung durchsuchen") && !has(&nodes, "Verbindungsziel"), "{nodes:?}");
        // Titel einer Seite: alles darauf
        let nodes = page_nodes(&mut dlg, &mut app, Shown::Search("liveupdate"));
        assert!(has(&nodes, "Bei jedem Start nach Updates suchen") && has(&nodes, "Jetzt prüfen"), "{nodes:?}");
        assert!(page_nodes(&mut dlg, &mut app, Shown::Search("gibtsnicht")).iter().all(|(l, _)| l.is_empty()));
        // Zeichnen allein ändert nichts
        assert!(dlg.cfg == dlg.orig && dlg.programs == dlg.orig_programs && dlg.rustdesk == dlg.orig_rustdesk && dlg.help == dlg.orig_help && dlg.personal.to_default() == dlg.orig_personal);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Eigene Adresse und Passwort stehen in `databases.json`, das Passwort verschlüsselt, nichts davon in der
    /// Datenbank. Die Suche nimmt sie, geleert gilt wieder die eingebaute.
    #[test]
    fn own_update_address_is_saved_per_pc() {
        let (mut app, dir, _g) = test_app("adresse");
        assert_eq!(app.update_access(), crate::update::access_with("", "", "", crate::update::builtin()));
        let mut dlg = new_dlg(&app, Page::LiveUpdate);
        dlg.upd_url = " https://git.example.com/team/tool/releases ".into();
        dlg.cfg.insert(upd::USER_KEY.into(), " leser ".into());
        *dlg.upd_pass = "Geheim-7".into();
        dlg.save(&mut app);
        let text = std::fs::read_to_string(dir.join("databases.json")).unwrap();
        assert!(text.contains("https://git.example.com/team/tool/releases") && !text.contains("Geheim-7"));
        assert!([upd::URL_KEY, upd::USER_KEY, upd::PASS_KEY].iter().all(|k| app.db.get_setting(k).is_none()), "nicht in der Datenbank");
        let access = app.update_access().unwrap();
        assert_eq!((access.repo.as_str(), access.auth.as_str()), ("https://git.example.com/api/v1/repos/team/tool", "Basic bGVzZXI6R2VoZWltLTc="));
        // Unverändert gespeichert bleibt das verschlüsselte Passwort, wie es ist
        let sealed = app.cfg_str(upd::PASS_KEY);
        let mut dlg = new_dlg(&app, Page::LiveUpdate);
        assert_eq!((dlg.upd_url.as_str(), dlg.upd_pass.as_str()), ("https://git.example.com/team/tool/releases", "Geheim-7"));
        dlg.save(&mut app);
        assert_eq!(app.cfg_str(upd::PASS_KEY), sealed);
        (dlg.upd_url, *dlg.upd_pass) = (String::new(), String::new());
        dlg.cfg.insert(upd::USER_KEY.into(), String::new());
        dlg.save(&mut app);
        assert_eq!(app.update_access(), crate::update::access_with("", "", "", crate::update::builtin()));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// In allen Fenstern mit Baum lässt sich die Grenze ziehen, die Breite bleibt gemerkt. Ein Doppelklick vergisst sie.
    #[test]
    fn tree_width_is_kept() {
        use crate::dialogs::{groups::Groups, users::UsersDlg};
        use crate::model::{Credential, SettingProfile};
        let (mut app, dir, _g) = test_app("baumbreite");
        let root = crate::model::ROOT_FOLDER;
        let all: [(&str, Box<dyn DialogView>); 4] = [
            (TREE_KEY, Box::new(new_dlg(&app, Page::General))),
            ("GroupSettingsTree", Box::new(Groups::<SettingProfile>::new_in(&app, root))),
            ("GroupCredentialsTree", Box::new(Groups::<Credential>::new_in(&app, root))),
            ("UsersTree", Box::new(UsersDlg::new(&app))),
        ];
        for (key, mut dlg) in all {
            let ctx = egui::Context::default();
            ctx.set_fonts(frameject::fonts::font_definitions());
            crate::theme::apply(&ctx, &app.pal, crate::theme::ThemeMode::Light);
            let mut time = 0.0;
            let mut frame = |app: &mut App, events: Vec<egui::Event>| {
                time += 0.05;
                let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1400.0, 900.0))), time: Some(time), events, ..Default::default() };
                let mut out = ctx.run_ui(raw, |ui| assert!(dlg.show(ui.ctx(), app)));
                out.textures_delta.clear();
                out.platform_output.cursor_icon == egui::CursorIcon::ResizeHorizontal
            };
            let at = |x: f32| egui::pos2(x, 450.0);
            let press = |x: f32, pressed| egui::Event::PointerButton { pos: at(x), button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            // Von der Mitte nach links, sonst träfe die Suche zuerst den Rand des Fensters
            let find = |app: &mut App, frame: &mut dyn FnMut(&mut App, Vec<egui::Event>) -> bool| {
                (0..175).map(|i| 700.0 - 3.0 * i as f32).find(|x| {
                    frame(app, vec![egui::Event::PointerMoved(at(*x))]);
                    frame(app, vec![])
                })
            };
            let x = find(&mut app, &mut frame).unwrap_or_else(|| panic!("{key}: keine Grenze"));
            assert_eq!(app.cfg_str(key), "", "{key}: nur gezeigt");
            frame(&mut app, vec![press(x, true)]);
            frame(&mut app, vec![egui::Event::PointerMoved(at(x + 60.0))]);
            frame(&mut app, vec![press(x + 60.0, false)]);
            let kept: f32 = app.cfg_str(key).parse().unwrap_or_else(|_| panic!("{key}: {:?}", app.cfg_str(key)));
            let now = find(&mut app, &mut frame).unwrap();
            assert!((now - x - 60.0).abs() < 8.0 && kept > 200.0, "{key}: {x} {now} {kept}");
            (0..10).for_each(|_| { frame(&mut app, vec![]); });
            for pressed in [true, false, true, false] {
                frame(&mut app, vec![press(now, pressed)]);
            }
            assert_eq!(app.cfg_str(key), "", "{key}: Doppelklick");
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Öffnen allein merkt keine Größe, eine gemerkte gilt beim nächsten Mal genau so wieder.
    #[test]
    fn window_size_is_kept() {
        let (mut app, dir, _g) = test_app("groesse");
        let mut show = |app: &mut App| {
            // Je Durchgang ein frischer Kontext wie nach einem Neustart
            let ctx = egui::Context::default();
            ctx.set_fonts(frameject::fonts::font_definitions());
            crate::theme::apply(&ctx, &app.pal, crate::theme::ThemeMode::Light);
            let mut dlg = new_dlg(app, Page::General);
            let mut rect = egui::Rect::NOTHING;
            for _ in 0..5 {
                let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1400.0, 900.0))), ..Default::default() };
                let mut out = ctx.run_ui(raw, |ui| assert!(dlg.show(ui.ctx(), app)));
                out.textures_delta.clear();
                rect = ctx.memory(|m| m.area_rect(egui::Id::unique("options_dlg"))).unwrap_or(rect);
            }
            rect.size()
        };
        let first = show(&mut app);
        assert_eq!(app.cfg_str(SIZE_KEY), "", "nur geöffnet");
        app.set_cfg(SIZE_KEY, "700:450");
        let small = show(&mut app);
        assert_eq!(app.cfg_str(SIZE_KEY), "700:450", "bleibt, schrumpft nicht");
        assert!((first - small - (SIZE - vec2(700.0, 450.0))).abs().max_elem() < 2.0, "{first} {small}");
        // Unsinn zählt nicht
        for bad in ["", "murks", "NaN:3", "700"] {
            app.set_cfg(SIZE_KEY, bad);
            assert!((show(&mut app) - first).abs().max_elem() < 1.0, "{bad}");
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// "Anwenden" macht den geschriebenen Stand zum Vergleich: was danach jemand anders ändert, überschreibt ein
    /// späteres "OK" nicht.
    #[test]
    fn apply_then_ok_writes_only_new_changes() {
        let (mut app, dir, _g) = test_app("anwenden");
        let mut dlg = new_dlg(&app, Page::Connections);
        setb(&mut dlg.cfg, "WarnLogoff", true);
        dlg.programs.putty.putty_path = "C:\\Tools\\putty.exe".into();
        dlg.save(&mut app);
        assert!(app.cfg_bool("WarnLogoff") && dlg.cfg == dlg.orig && dlg.programs == dlg.orig_programs);
        app.set_cfg_bool("WarnLogoff", false);
        setb(&mut dlg.cfg, "PingIpv4", true);
        dlg.save(&mut app);
        assert!(!app.cfg_bool("WarnLogoff") && app.cfg_bool("PingIpv4"));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
