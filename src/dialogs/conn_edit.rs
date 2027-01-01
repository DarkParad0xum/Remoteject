//! Verbindung bearbeiten / Neue Verbindung.

use crate::saving::{self, Saving};
use crate::app::{App, DialogView, Node};
use crate::dialogs::icon_picker::IconPicker;
use crate::dialogs::proto_ui::{self, ColorDialog, DescEditor, Origin};
use crate::i18n::{t, tf, tk};
use crate::icons::{self, Glyph};
use crate::model::*;
use crate::ui_util::{self, caption, group_box};
use egui::{vec2, RichText, Sense};
use std::sync::{Arc, Mutex};

/// Verbindung bearbeiten
pub fn open_edit(app: &mut App, conn_id: &str) {
    let Some(c) = app.conn(conn_id).cloned() else { return };
    let d = ConnEdit::new(app, c, false);
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=connsaving, connwaiting): die erste Verbindung beim Speichern, `holder` speichert
/// gerade.
pub fn demo_saving(app: &mut App, holder: Option<&str>) {
    let Some(c) = app.conns.iter().find(|c| !c.deleted).cloned() else { return };
    let mut d = ConnEdit::new(app, c, false);
    d.saving = app.demo_saving(holder);
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=connedit): die erste Verbindung, auf dem Reiter aus `REMOTEJECT_CONNEDIT_TAB`
/// (0 Allgemein, 1 Einstellungen, ...; ohne: der erste).
pub fn demo(app: &mut App) {
    let Some(c) = app.conns.iter().find(|c| !c.deleted).cloned() else { return };
    let mut d = ConnEdit::new(app, c, false);
    if let Some(tab) = std::env::var("REMOTEJECT_CONNEDIT_TAB").ok().and_then(|v| v.parse().ok()) {
        d.tab = tab;
    }
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=conninherit): die Verbindung im geschützten Ordner der Demo, die alles erbt
/// (Reiter aus `REMOTEJECT_CONNEDIT_TAB`); `folder`: dieser Ordner, auf dem Reiter Einstellungen. Legt
/// dafür Einstellungen und ein Programm an die Wurzel, nur in der Demo-Datenbank.
pub fn demo_inherit(app: &mut App, folder: bool) {
    if app.demo.is_none() {
        return;
    }
    let Some(c) = app.conns.iter().find(|c| !c.deleted && !same_id(&c.parent, ROOT_FOLDER) && !app.in_personal(&c.parent)).cloned() else { return };
    let mut p = SettingProfile::new(Protocol::Rdp, true);
    p.name = "RDP Standard".into();
    let vpn = ExtApp { name: "VPN verbinden".into(), path: "rasdial.exe".into(), ..Default::default() };
    let (Some(mut root), Ok(id)) = (app.folder(ROOT_FOLDER).cloned(), app.db.save_app(&vpn)) else { return };
    app.apps.push(ExtApp { id, ..vpn });
    root.settings = vec![p.id.clone()];
    root.apps_before = vec![id];
    if !app.save_profile(p) {
        return;
    }
    app.save_folder(root);
    if folder {
        crate::dialogs::folder_edit::demo_inherit(app, &c.parent);
        return;
    }
    let mut d = ConnEdit::new(app, c, false);
    d.tab = std::env::var("REMOTEJECT_CONNEDIT_TAB").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=connnew): neue Verbindung im geschützten Ordner der Demo.
pub fn demo_new(app: &mut App) {
    let Some(parent) = app.conns.iter().find(|c| !c.deleted && !same_id(&c.parent, ROOT_FOLDER) && !app.in_personal(&c.parent)).map(|c| c.parent.clone()) else { return };
    open_new(app, &parent, None);
}

/// Foto (REMOTEJECT_DIALOG=rdpnote): Bearbeiten der ersten RDP-Verbindung auf dem Reiter Einstellungen,
/// mit einem persönlichen Standard für Fenster und Auflösung. Schreibt den Standard ins Konto,
/// deshalb nur in der Demo-Datenbank (`App::demo`), sonst tut es nichts.
pub fn demo_personal_note(app: &mut App) {
    if app.demo.is_none() {
        return;
    }
    let Some(c) = app.conns.iter().find(|c| !c.deleted && c.protocol == Protocol::Rdp).cloned() else { return };
    let vals = crate::rdp_personal::WindowVals { display: RdpDisplay::Tab, resolution: "1920x1080".into(), ..Default::default() };
    let _ = app.set_rdp_default(crate::rdp_personal::RdpDefault { window: Some(vals), ..Default::default() });
    let mut d = ConnEdit::new(app, c, false);
    d.tab = 1;
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=webcred): Webseite der Demo mit eigenen Anmeldedaten, Dialog auf dem Reiter
/// Anmeldedaten (Formularfelder erkennen, Verzögerung).
pub fn demo_web_cred(app: &mut App) {
    let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
    c.name = "Portal".into();
    c.target = "https://portal.example.invalid/login".into();
    let mut d = ConnEdit::new(app, c, true);
    d.cred_src = Source::Own;
    d.own_cred.username = "admin".into();
    d.own_cred.extra.web_auth_mode = 2;
    d.own_cred.extra.web_fill_delay_ms = 1500;
    d.tab = std::env::var("REMOTEJECT_CONNEDIT_TAB").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    // REMOTEJECT_DETECT_URL: Erkennung gegen diese Seite gleich starten, das Foto wartet auf ihr Ergebnis
    #[cfg(windows)]
    if let Ok(url) = std::env::var("REMOTEJECT_DETECT_URL") {
        d.conn.target = url.clone();
        crate::web::detect_start(&d.key, &url);
    }
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=webform): Webseite mit Gruppenanmeldedaten und eigenen Formularfeldern
/// (`REMOTEJECT_WEB_ADVANCED=1` klappt sie auf).
pub fn demo_web_form(app: &mut App) {
    let mut cred = Credential::new(Protocol::Web, true);
    cred.name = t("Portale", "Portals").into();
    cred.username = "admin".into();
    cred.password = "demo".into();
    let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
    c.name = "Portal".into();
    c.target = "https://portal.example.invalid/login".into();
    c.additional.web_form = Some(WebForm { auto_submit: true, auth_mode: 2, user_element: "login-name".into(), pass_element: "login-pass".into(), ..WebForm::of(&cred.extra) });
    let id = cred.id.clone();
    app.save_cred(cred);
    let mut d = ConnEdit::new(app, c, true);
    (d.cred_src, d.group_cred) = (Source::Group, Some(id));
    d.tab = 2;
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=vncsettings): neue VNC-Verbindung auf dem Reiter Einstellungen, mit
/// `REMOTEJECT_VNC_APP=tight|ultra` statt des eingebauten Viewers, `REMOTEJECT_VNC_SSH=1` mit SSH-Tunnel.
pub fn demo_vnc(app: &mut App) {
    let mut c = Connection::new(ROOT_FOLDER, Protocol::Vnc);
    c.name = crate::i18n::sample("Linux-Server", "Linux server").into();
    c.target = "linux01.example.invalid".into();
    let mut d = ConnEdit::new(app, c, true);
    d.set_src = Source::Own;
    if let (ProtoSettings::Vnc(v), Ok(w)) = (&mut d.own_settings, std::env::var("REMOTEJECT_VNC_APP")) {
        v.builtin = false;
        v.app = if w == "ultra" { VncApp::UltraVnc } else { VncApp::TightVnc };
    }
    if let (ProtoSettings::Vnc(v), Some(_)) = (&mut d.own_settings, std::env::var_os("REMOTEJECT_VNC_SSH")) {
        v.ssh_tunnel = true;
        v.ssh_user = "admin".into();
        v.ssh_password = "geheim123".into();
    }
    d.tab = 1;
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=termsettings): neue SSH-Verbindung (Protokoll PuTTY) auf dem Reiter Einstellungen,
/// Terminal "Eingebaut" gewählt.
pub fn demo_term(app: &mut App) {
    let mut c = Connection::new(ROOT_FOLDER, Protocol::Putty);
    c.name = crate::i18n::sample("Linux-Server", "Linux server").into();
    c.target = "linux01.example.invalid".into();
    let mut d = ConnEdit::new(app, c, true);
    d.set_src = Source::Own;
    if let ProtoSettings::Putty(p) = &mut d.own_settings {
        p.builtin = Some(true);
    }
    d.tab = 1;
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=transfersettings, `REMOTEJECT_TRANSFER=ftp|webdav`): neuer Dateitransfer auf dem Reiter
/// Einstellungen
pub fn demo_transfer(app: &mut App) {
    let p = match std::env::var("REMOTEJECT_TRANSFER").as_deref() {
        Ok("ftp") => Protocol::Ftp,
        Ok("webdav") => Protocol::WebDav,
        _ => Protocol::Sftp,
    };
    let mut c = Connection::new(ROOT_FOLDER, p);
    c.name = crate::i18n::sample("Webserver", "Web server").into();
    c.target = "srv-web01.example.invalid".into();
    let mut d = ConnEdit::new(app, c, true);
    d.set_src = Source::Own;
    d.tab = 1;
    app.open_dialog(Box::new(d));
}

/// Neue Verbindung im Ordner
pub fn open_new(app: &mut App, parent: &str, protocol: Option<Protocol>) {
    let p = protocol.or_else(|| Protocol::from_guid(&app.cfg_str("DefaultProtocol"))).unwrap_or(Protocol::Rdp);
    let parent = if app.folder(parent).is_some() { parent.to_string() } else { ROOT_FOLDER.to_string() };
    let c = Connection::new(&parent, p);
    let d = ConnEdit::new(app, c, true);
    app.open_dialog(Box::new(d));
}

/// Im Servernamen verbotene Zeichen (RDP).
const FORBIDDEN: &str = "\\/*?\"<>|`~!@#$%^&()=+[]{};,' ";

fn invalid_chars(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if FORBIDDEN.contains(c) && !out.contains(c) {
            out.push(c);
        }
    }
    out
}

/// Schließen über die Kopfleiste fragt nach, wenn im Dialog etwas geändert wurde ("Abbrechen" sagt
/// es schon selbst und fragt nicht).
#[derive(Default)]
pub(crate) struct CloseGuard {
    /// Inhalt beim Öffnen
    pub opened: String,
    discard: std::rc::Rc<std::cell::Cell<bool>>,
}

impl CloseGuard {
    /// "Verwerfen" bestätigt?
    pub fn confirmed(&self) -> bool {
        self.discard.get()
    }

    /// Dialog soll zu: `true`, wenn er offen bleibt und erst gefragt wird.
    pub fn keep_open(&self, app: &mut App, title: &str, changed: bool) -> bool {
        if changed {
            let d = self.discard.clone();
            app.ask(title, t("Die Änderungen sind noch nicht gespeichert. Verwerfen?", "The changes have not been saved yet. Discard them?"), Box::new(move |_| d.set(true)));
        }
        changed
    }
}

fn json<T: serde::Serialize>(x: &T) -> String {
    serde_json::to_string(x).unwrap_or_default()
}

fn valid_mac(s: &str) -> bool {
    s.chars().filter(|c| c.is_ascii_hexdigit()).count() == 12 && s.chars().all(|c| c.is_ascii_hexdigit() || ":-. ".contains(c))
}

type MacJob = Arc<Mutex<Option<Option<String>>>>;

struct ConnEdit {
    key: String,
    is_new: bool,
    conn: Connection,
    tab: usize,
    set_src: Source,
    own_settings: ProtoSettings,
    own_setting_id: Option<String>,
    group_setting: Option<String>,
    cred_src: Source,
    own_cred: Credential,
    own_cred_id: Option<String>,
    group_cred: Option<String>,
    desc: DescEditor,
    mac_job: Option<MacJob>,
    color_dlg: Option<ColorDialog>,
    icon_dlg: Option<IconPicker>,
    /// Höhe des unteren Blocks (Anmeldedaten, Einstellungen) im letzten Bild, für den Abstand
    /// darüber
    bottom_h: f32,
    /// Stände beim Öffnen, zum Zusammenführen mit einem anderen PC
    base: Connection,
    base_cred: Option<Credential>,
    base_setting: Option<SettingProfile>,
    /// Eingaben je Verbindungsart, falls beim Anlegen hin und her gewechselt wird
    drafts: Vec<(Protocol, ProtoSettings, Credential)>,
    guard: CloseGuard,
    /// Speichern im Hintergrund
    saving: Saving<String>,
}

enum Act {
    None,
    Save,
    Cancel,
    Mac,
    Proto(Protocol),
}

impl ConnEdit {
    fn new(app: &App, conn: Connection, is_new: bool) -> Self {
        let key = format!("conn_edit_{}", conn.id);
        let set_src = if is_new { Source::Inherit } else { app.settings_source(&conn) };
        let cred_src = if is_new { Source::Inherit } else { app.cred_source(&conn) };
        let own_setting_id = if set_src == Source::Own { conn.setting.clone() } else { None };
        let own_settings = match own_setting_id.as_deref().and_then(|id| app.profile(id)) {
            Some(p) if p.protocol == conn.protocol => p.data.clone(),
            // Neue Verbindung: "Eingeben" beginnt mit den Vorgaben für neue Einstellungen
            _ if is_new => app.inherited_settings(&conn.parent, conn.protocol).unwrap_or_else(|| ProtoSettings::default_for(conn.protocol)),
            _ => app.effective_settings(&conn),
        };
        let group_setting = if set_src == Source::Group { conn.setting.clone() } else { None };
        let own_cred_id = if cred_src == Source::Own { conn.credential.clone() } else { None };
        let own_cred = match own_cred_id.as_deref().and_then(|id| app.cred(id)) {
            Some(c) => c.clone(),
            None => Self::fresh_cred(app, &conn),
        };
        let group_cred = if cred_src == Source::Group { conn.credential.clone() } else { None };
        let desc = DescEditor::new(&key, &conn.description, &conn.description_ex);
        let mut d = ConnEdit {
            key,
            is_new,
            base: conn.clone(),
            base_cred: own_cred_id.as_deref().and_then(|id| app.cred(id)).cloned(),
            base_setting: own_setting_id.as_deref().and_then(|id| app.profile(id)).cloned(),
            drafts: Vec::new(),
            guard: CloseGuard::default(),
            saving: Saving::default(),
            conn,
            tab: 0,
            set_src,
            own_settings,
            own_setting_id,
            group_setting,
            cred_src,
            own_cred,
            own_cred_id,
            group_cred,
            desc,
            mac_job: None,
            color_dlg: None,
            icon_dlg: None,
            bottom_h: 150.0,
        };
        d.guard.opened = d.edited();
        d
    }

    /// Alle Eingaben, wie sie gerade im Dialog stehen (als JSON)
    fn edited(&self) -> String {
        let src = |s: Source| s as u8;
        serde_json::to_string(&(&self.conn, src(self.set_src), &self.own_settings, &self.group_setting, src(self.cred_src), &self.own_cred, &self.group_cred, self.desc.plain(), self.desc.markup())).unwrap_or_default()
    }

    /// Neue eigene Anmeldedaten, Benutzer und Domäne aus den wirksamen übernommen.
    fn fresh_cred(app: &App, conn: &Connection) -> Credential {
        let mut c = Credential::new(conn.protocol, false);
        if !conn.id.is_empty() {
            if let Some(e) = app.effective_credential(conn) {
                if e.protocol == conn.protocol {
                    c.username = e.username.clone();
                    c.domain = e.domain.clone();
                }
            }
        }
        c
    }

    fn set_protocol(&mut self, app: &App, p: Protocol) {
        if self.conn.protocol == p {
            return;
        }
        let old_icon = icons::icon_for_protocol(self.conn.protocol);
        if self.conn.icon.is_empty() || same_id(&self.conn.icon, old_icon) {
            self.conn.icon = icons::icon_for_protocol(p).to_string();
        }
        let old = std::mem::replace(&mut self.conn.protocol, p);
        self.drafts.retain(|d| d.0 != old);
        self.drafts.push((old, self.own_settings.clone(), self.own_cred.clone()));
        if p != Protocol::Rdp {
            self.conn.additional.is_hyperv_host = false;
        }
        if let Some(i) = self.drafts.iter().position(|d| d.0 == p) {
            (_, self.own_settings, self.own_cred) = self.drafts.remove(i);
        } else {
            self.own_settings = app.inherited_settings(&self.conn.parent, p).unwrap_or_else(|| ProtoSettings::default_for(p));
            let typed = std::mem::replace(&mut self.own_cred, Self::fresh_cred(app, &self.conn));
            // Schon eingetippte Anmeldung gilt auch für die neue Art
            if self.cred_src == Source::Own {
                self.own_cred.username = typed.username;
                self.own_cred.password = typed.password;
                self.own_cred.domain = typed.domain;
            }
        }
        self.group_setting = None;
        self.group_cred = None;
        if self.set_src == Source::Group {
            self.set_src = Source::Inherit;
        }
        if self.cred_src == Source::Group {
            self.cred_src = Source::Inherit;
        }
    }

    /// Einstellungen, die ohne "Eingeben" gelten würden (nur zur Anzeige).
    fn shown_settings(&self, app: &App) -> ProtoSettings {
        let p = self.conn.protocol;
        match self.set_src {
            Source::Group => self
                .group_setting
                .as_deref()
                .and_then(|id| app.profile(id))
                .filter(|x| x.protocol == p)
                .map(|x| x.data.clone())
                .unwrap_or_else(|| ProtoSettings::default_for(p)),
            _ => app.inherited_settings(&self.conn.parent, p).unwrap_or_else(|| app.fallback_settings(p)),
        }
    }

    fn shown_cred(&self, app: &App) -> Credential {
        let p = self.conn.protocol;
        let c = match self.cred_src {
            Source::Group => self.group_cred.as_deref().and_then(|id| app.cred(id)).cloned(),
            _ => app.inherited_credential(&self.conn.parent, p),
        };
        c.filter(|c| c.protocol == p).unwrap_or_else(|| Credential::new(p, false))
    }

    /// Herkunft der Einstellungen, wie sie jetzt gewählt sind; `None` bei eigenen Werten.
    fn settings_origin<'a>(&self, app: &'a App) -> Option<Origin<'a>> {
        match self.set_src {
            Source::Own => None,
            Source::Group => self.group_setting.as_deref().and_then(|id| app.profile(id)).map(|p| Origin::Group(app.scoped_label(&p.name, &p.scope))),
            Source::Inherit => Some(match app.inherited_settings_from(&self.conn.parent, self.conn.protocol) {
                Some((f, p)) => Origin::Folder(&p.name, f),
                None => Origin::Nothing(t("Kein Ordner darüber gibt Einstellungen vor, es gelten die Standardwerte", "No folder above provides settings, the default values apply")),
            }),
        }
    }

    /// Wie `settings_origin` für die Anmeldedaten.
    fn cred_origin<'a>(&self, app: &'a App) -> Option<Origin<'a>> {
        match self.cred_src {
            Source::Own => None,
            Source::Group => self.group_cred.as_deref().and_then(|id| app.cred(id)).map(|c| Origin::Group(app.scoped_label(&c.name, &c.scope))),
            Source::Inherit => Some(match app.inherited_credential_from(&self.conn.parent, self.conn.protocol) {
                Some((f, c)) => Origin::Folder(&c.name, f),
                None => Origin::Nothing(t("Kein Ordner darüber gibt Anmeldedaten vor", "No folder above provides credentials")),
            }),
        }
    }

    /// `page_h`: Höhe des Reiters (er scrollt, `available_height` ist darin unendlich)
    fn ui_general(&mut self, ui: &mut egui::Ui, app: &App, page_h: f32) {
        let start = ui.cursor().min.y;
        caption(ui, t("Verbindungsname", "Connection name"));
        ui_util::text_full(ui, &mut self.conn.name, true);
        proto_ui::place_row(ui, app, &self.conn.parent, self.is_new);
        caption(ui, t("Server", "Server"));
        let hint = match self.conn.protocol {
            Protocol::Web => "https://",
            Protocol::ExtApp => "%hostname%",
            _ => "",
        };
        ui.add(egui::TextEdit::singleline(&mut self.conn.target).desired_width(f32::INFINITY).hint_text(hint));
        if self.conn.protocol == Protocol::Rdp {
            let bad = invalid_chars(self.conn.target.trim());
            if !bad.is_empty() {
                ui.label(RichText::new(tf("Ungültige Zeichen im Servernamen: {}", "Invalid characters in server name: {}", &[&bad])).color(app.pal.danger));
            }
            ui.checkbox(&mut self.conn.additional.is_hyperv_host, t("Hyper-V Host", "Hyper-V host"));
        }
        // Unterer Block unten am Reiter: Abstand mit seiner gemessenen Höhe aus dem letzten Bild.
        // Eine feste Annahme ließ das Fenster Bild für Bild wachsen, sobald der Block höher war.
        let rest = page_h - (ui.cursor().min.y - start) - self.bottom_h - 2.0;
        if rest > 0.0 {
            ui.add_space(rest);
        }
        let top = ui.cursor().min.y;
        let p = self.conn.protocol;
        // Anmeldedaten und Einstellungen untereinander über die volle Breite, damit lange Namen
        // samt Ordnerpfad in die Auswahl passen
        group_box(ui, t("Anmeldedaten", "Credentials"), |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.cred_src, Source::Inherit, t("Erben", "Inherit"));
                ui.radio_value(&mut self.cred_src, Source::Own, t("Eingeben", "Enter"));
                ui.radio_value(&mut self.cred_src, Source::Group, t("Gruppeneinstellungen", "Group settings"));
            });
            // Nur, was hier im Bereich liegt
            let opts: Vec<(Option<String>, String)> = app.cred_choices(Some(p), &self.conn.parent).into_iter().map(|x| (Some(x.0), x.1)).collect();
            let w = ui.available_width() - 8.0;
            match self.cred_origin(app).filter(|_| self.cred_src == Source::Inherit) {
                Some(o) => proto_ui::origin_row(ui, app, &o),
                None => {
                    ui.add_enabled_ui(self.cred_src == Source::Group, |ui| {
                        ui_util::combo(ui, (&self.key, "cred_grp"), w, &mut self.group_cred, &opts);
                    });
                }
            }
        });
        group_box(ui, t("Einstellungen", "Settings"), |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.set_src, Source::Inherit, t("Erben", "Inherit"));
                ui.radio_value(&mut self.set_src, Source::Own, t("Eingeben", "Enter"));
                ui.radio_value(&mut self.set_src, Source::Group, t("Gruppeneinstellungen", "Group settings"));
            });
            let opts: Vec<(Option<String>, String)> = app.profile_choices(Some(p), &self.conn.parent).into_iter().map(|x| (Some(x.0), x.1)).collect();
            let w = ui.available_width() - 8.0;
            match self.settings_origin(app).filter(|_| self.set_src == Source::Inherit) {
                Some(o) => proto_ui::origin_row(ui, app, &o),
                None => {
                    ui.add_enabled_ui(self.set_src == Source::Group, |ui| {
                        ui_util::combo(ui, (&self.key, "set_grp"), w, &mut self.group_setting, &opts);
                    });
                }
            }
        });
        self.bottom_h = ui.cursor().min.y - top;
    }

    /// Zusatzdaten; `enabled == false`: nur ansehen (die Liste scrollt trotzdem).
    fn ui_extra(&mut self, ui: &mut egui::Ui, app: &App, enabled: bool) -> bool {
        let mut start = false;
        ui_util::caption_blue(ui, &app.pal, t("MAC-Adresse", "MAC address"));
        ui.add_enabled_ui(enabled, |ui| ui.horizontal(|ui| {
            let w = (ui.available_width() - 120.0).max(80.0).min(260.0);
            ui.add(egui::TextEdit::singleline(&mut self.conn.mac).desired_width(w).hint_text("00:11:22:33:44:55"));
            let busy = self.mac_job.is_some();
            let can = !busy && !self.conn.target.trim().is_empty();
            if ui_util::icon_button(ui, Glyph::Search, t("Ermitteln", "Detect"), can).clicked() {
                start = true;
            }
            if busy {
                ui.spinner();
            }
        }));
        ui.add_space(6.0);
        caption(ui, t("Zusatzdaten", "Additional data"));
        proto_ui::extra_grid(ui, app, &mut self.conn.extra, &format!("{}_extra", self.key), enabled);
        start
    }

    fn ui_apps(&mut self, ui: &mut egui::Ui, app: &App, enabled: bool, page_h: f32) {
        let h = ((page_h - 150.0) / 2.0).max(80.0);
        group_box(ui, t("Starte vor dem Verbinden", "Start before connecting"), |ui| {
            proto_ui::apps_list(ui, app, &mut self.conn.apps_before, &format!("{}_before", self.key), h, enabled, Some(&self.conn.parent), true);
        });
        group_box(ui, t("Starte beim beenden der Verbindung", "Start when the connection ends"), |ui| {
            proto_ui::apps_list(ui, app, &mut self.conn.apps_after, &format!("{}_after", self.key), h, enabled, Some(&self.conn.parent), false);
        });
    }

    fn validate(&self, app: &App) -> Result<(), String> {
        if self.conn.name.trim().is_empty() {
            return Err(t("Bitte einen Verbindungsnamen angeben.", "Please enter a connection name.").into());
        }
        let target = self.conn.target.trim();
        if target.is_empty() && self.conn.protocol != Protocol::ExtApp {
            return Err(t("Bitte einen Server angeben.", "Please enter a server.").into());
        }
        if self.conn.protocol == Protocol::Rdp {
            let bad = invalid_chars(target);
            if !bad.is_empty() {
                return Err(tf("Der Servername enthält ungültige Zeichen: {}", "The server name contains invalid characters: {}", &[&bad]));
            }
        }
        let mac = self.conn.mac.trim();
        if !mac.is_empty() && !same_id(mac, self.base.mac.trim()) && !valid_mac(mac) {
            return Err(t("Die MAC-Adresse ist ungültig. Sie hat zwölf Stellen, etwa 00:11:22:33:44:55.", "The MAC address is invalid. It has twelve digits, for example 00:11:22:33:44:55.").into());
        }
        // Gruppeneinträge nur aus dem Bereich, in dem die Verbindung liegt
        let here = &self.conn.parent;
        if self.set_src == Source::Group && self.group_setting.as_deref().and_then(|id| app.profile(id)).filter(|p| app.in_scope(&p.scope, here)).is_none() {
            return Err(t("Bitte Gruppeneinstellungen auswählen.", "Please choose group settings.").into());
        }
        if self.cred_src == Source::Group && self.group_cred.as_deref().and_then(|id| app.cred(id)).filter(|c| app.in_scope(&c.scope, here)).is_none() {
            return Err(t("Bitte Gruppenanmeldedaten auswählen.", "Please choose group credentials.").into());
        }
        Ok(())
    }

    /// Speichern ohne Oberfläche, wartend.
    #[cfg(test)]
    fn save(&mut self, app: &mut App) -> Result<(), String> {
        let name = app.grouped(|app| self.save_in(app))?;
        self.saved(app, name);
        Ok(())
    }

    /// Nach der Bestätigung.
    fn saved(&mut self, app: &mut App, name: String) {
        if self.is_new {
            if let Some(f) = app.folder_mut(&self.conn.parent) {
                if !f.expanded {
                    f.expanded = true;
                    let fid = f.id.clone();
                    app.db.set_folder_expanded(&fid, true);
                }
            }
            app.selected = Some(Node::Conn(self.conn.id.clone()));
            app.log("Info", &format!("{} -> {}", t("Verbindung angelegt", "Connection created"), name), "Remoteject.Connection.Save");
        } else {
            app.log("Info", &format!("{} -> {}", t("Verbindung gespeichert", "Connection saved"), name), "Remoteject.Connection.Save");
        }
    }

    /// Verbindung samt eigenen Einstellungen und Anmeldedaten in einem Vorgang speichern: entweder alles
    /// oder nichts, dann bleibt der Dialog offen.
    fn save_in(&mut self, app: &mut App) -> Result<String, crate::fault::Fault> {
        use crate::dbfile::merge::{gone_text, typed};
        let mut c = self.conn.clone();
        c.name = c.name.trim().to_string();
        c.target = c.target.trim().to_string();
        c.mac = c.mac.trim().to_string();
        c.extra = proto_ui::clean_extra(&c.extra);
        if self.desc.changed_from(&c.description, &c.description_ex) {
            c.description = self.desc.plain();
            c.description_ex = self.desc.markup();
        }
        // Der jetzige Stand: eine Änderung von einem anderen PC, seit der Dialog offen ist
        let theirs = if self.is_new { None } else { Some(app.conn(&c.id).filter(|x| !x.deleted || self.base.deleted).cloned().ok_or_else(gone_text)?) };
        // Eigene Einstellungen und Anmeldedaten liegen im Bereich des Ordners der Verbindung (wie
        // beim Verschieben): in einem geschützten Ordner unter dessen Schlüssel, auch wenn sie
        // bisher woanders lagen
        let own_scope = theirs.as_ref().unwrap_or(&c).parent.clone();
        match self.set_src {
            Source::Inherit => c.setting = None,
            Source::Group => c.setting = self.group_setting.clone(),
            Source::Own => {
                let id = self.own_setting_id.clone().unwrap_or_else(new_id);
                let mut p = SettingProfile { id: id.clone(), name: id.to_lowercase(), is_group: false, protocol: c.protocol, data: self.own_settings.clone(), scope: own_scope.clone() };
                if let Some(base) = &mut self.base_setting {
                    p.name = base.name.clone();
                    match app.profile(&id).cloned() {
                        Some(now) => p = typed(base, &p, &now, false)?,
                        None if json(&p) != json(base) => return Err(gone_text().into()),
                        // Unverändert und am anderen PC weg: dessen Umstellung gilt
                        None => {}
                    }
                    p.scope = own_scope.clone();
                }
                if self.base_setting.is_none() || app.profile(&id).is_some() {
                    app.save_profile(p);
                }
                c.setting = Some(id);
            }
        }
        match self.cred_src {
            Source::Inherit => c.credential = None,
            Source::Group => c.credential = self.group_cred.clone(),
            Source::Own => {
                let mut cr = self.own_cred.clone();
                cr.id = self.own_cred_id.clone().unwrap_or_else(|| cr.id.clone());
                cr.is_group = false;
                cr.protocol = c.protocol;
                let id = cr.id.clone();
                if let Some(base) = &mut self.base_cred {
                    match app.cred(&id).cloned() {
                        Some(now) => cr = typed(base, &cr, &now, true)?,
                        None if json(&cr) != json(base) => return Err(gone_text().into()),
                        None => {}
                    }
                } else {
                    cr.name = id.to_lowercase();
                }
                cr.scope = own_scope;
                if self.base_cred.is_none() || app.cred(&id).is_some() {
                    app.save_cred(cr);
                }
                c.credential = Some(id);
            }
        }
        // Eigene Anmeldedaten haben die Formularfelder schon selbst
        if self.cred_src == Source::Own || c.protocol != Protocol::Web {
            c.additional.web_form = None;
        }
        match theirs {
            Some(now) => c = typed(&mut self.base, &c, &now, false)?,
            None => c.sorting = app.conns.iter().filter(|x| same_id(&x.parent, &c.parent)).map(|x| x.sorting).max().unwrap_or(0) + 1,
        }
        let name = c.name.clone();
        let (setting, cred) = (c.setting.clone(), c.credential.clone());
        app.save_conn(c);
        // Eigene Einträge, die nach dem Umstellen niemand mehr benutzt
        if let Some(o) = self.own_setting_id.clone().filter(|o| !setting.is_some_and(|s| same_id(&s, o)) && app.profile(o).is_some()) {
            let r = app.db.delete_setting_profile(&o);
            if app.store_err(r) {
                app.profiles.retain(|p| !same_id(&p.id, &o));
            }
        }
        if let Some(o) = self.own_cred_id.clone().filter(|o| !cred.is_some_and(|s| same_id(&s, o)) && app.cred(o).is_some()) {
            let r = app.db.delete_credential(&o);
            if app.store_err(r) {
                app.creds.retain(|p| !same_id(&p.id, &o));
            }
        }
        Ok(name)
    }

    fn poll_mac(&mut self, app: &mut App) {
        // Beim Speichern käme sie zu spät und ginge verloren
        let Some(job) = self.mac_job.as_ref().filter(|_| !self.saving.busy()) else { return };
        let res = job.lock().ok().and_then(|mut g| g.take());
        let Some(res) = res else { return };
        self.mac_job = None;
        match res {
            Some(mac) => self.conn.mac = mac,
            None => app.error(
                t("MAC-Adresse", "MAC address"),
                t("Die MAC-Adresse konnte nicht ermittelt werden. Der Host muss eingeschaltet und im lokalen Netz erreichbar sein.", "The MAC address could not be detected. The host must be running and reachable in the local network."),
            ),
        }
    }
}

impl ConnEdit {
    /// Hinweis auf die persönliche RDP-Anzeige über den Einstellungen (die gezeigten Werte bleiben
    /// die gemeinsamen), dazu der Knopf zur Ausnahme. `true`: Knopf geklickt.
    fn personal_note(&self, ui: &mut egui::Ui, app: &App) -> bool {
        let Some(note) = app.personal_rdp_note(&self.conn) else { return false };
        let mut open = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(note).color(ui.visuals().weak_text_color()));
            if !self.is_new && ui.button(t("Meine Anzeige...", "My display...")).clicked() {
                open = true;
            }
        });
        ui.add_space(4.0);
        open
    }
}

impl DialogView for ConnEdit {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.guard.confirmed() {
            return false;
        }
        self.poll_mac(app);
        let dark = app.dark();
        // Ohne Recht (Leser, Datenbank nur lesend, im Ordner nur lesen): nur ansehen
        let ro = !app.can_edit_in(&self.conn.parent);
        let busy = self.saving.busy();
        let mut open = true;
        let mut act = Act::None;
        let mut open_color = false;
        let mut open_icon = false;
        let mut open_personal = false;
        let title = if self.is_new { t("Neue Verbindung", "New connection") } else { t("Verbindung bearbeiten", "Edit connection") };
        let key = self.key.clone();
        // Hoch genug für den längsten RDP-Reiter (Erweitert), auf kleinen Bildschirmen scrollt der
        // Reiter: die Knöpfe unten bleiben immer zu sehen
        let screen = ctx.content_rect().size();
        let size = vec2((screen.x - 30.0).clamp(560.0, 900.0), (screen.y - 60.0).clamp(300.0, 690.0));
        ui_util::dialog_window(ctx, &key, icons::system_glyph(&self.conn.icon).or_else(|| icons::system_glyph(icons::icon_for_protocol(self.conn.protocol))).unwrap_or(Glyph::Monitor), title, size, &mut open, |ui| {
            let app_ro: &App = app;
            let body_h = (ui.available_height() - 34.0).max(180.0);
            ui.horizontal_top(|ui| {
                self.saving.lock_fields(ui);
                // Verbindungsart
                ui.vertical(|ui| {
                    ui.set_width(200.0);
                    group_box(ui, t("Verbindungsart", "Connection type"), |ui| {
                        ui.set_min_height(body_h - 29.0);
                        let pal = app_ro.pal;
                        let list: Vec<Protocol> = if self.is_new { Protocol::ALL.to_vec() } else { vec![self.conn.protocol] };
                        for p in list {
                            let sel = p == self.conn.protocol;
                            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), if self.is_new { Sense::click() } else { Sense::hover() });
                            ui_util::name_option(&resp, self.is_new, sel, tk(p.label_key()));
                            if sel {
                                ui.painter().rect_filled(rect, 0.0, if self.is_new { pal.select } else { pal.select_weak });
                            } else if resp.hovered() {
                                ui.painter().rect_filled(rect, 0.0, pal.select_weak);
                            }
                            let ir = egui::Rect::from_min_size(rect.min + vec2(3.0, 2.0), vec2(16.0, 16.0));
                            icons::paint_icon_id(ui, ir, icons::icon_for_protocol(p), &app_ro.icon_tex, dark);
                            let col = if sel && self.is_new { pal.select_text } else { pal.text };
                            ui.painter().text(egui::pos2(rect.left() + 24.0, rect.center().y), egui::Align2::LEFT_CENTER, tk(p.label_key()), egui::TextStyle::Body.resolve(ui.style()), col);
                            if resp.clicked() && !sel && !ro {
                                act = Act::Proto(p);
                            }
                        }
                    });
                });
                // Details
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    group_box(ui, t("Details", "Details"), |ui| {
                        proto_ui::tab_strip(
                            ui,
                            &mut self.tab,
                            &[
                                t("Allgemein", "General"),
                                t("Einstellungen", "Settings"),
                                t("Anmeldedaten", "Credentials"),
                                t("Zusatzdaten", "Additional data"),
                                t("Externe Anwendungen", "External applications"),
                                t("Beschreibung", "Description"),
                            ],
                        );
                        let page_h = (body_h - 75.0).max(100.0);
                        proto_ui::tab_page(ui, |ui| {
                            ui.set_min_height(page_h);
                            ui.set_max_height(page_h);
                            match self.tab {
                                0 => {
                                    egui::ScrollArea::vertical().id_salt((&key, "gen_scroll")).auto_shrink([false, false]).show(ui, |ui| {
                                        ui.add_enabled_ui(!ro, |ui| self.ui_general(ui, app_ro, page_h));
                                    });
                                }
                                1 => {
                                    egui::ScrollArea::vertical().id_salt((&key, "set_scroll")).auto_shrink([false, false]).show(ui, |ui| {
                                        if let Some(o) = self.settings_origin(app_ro) {
                                            proto_ui::origin_row(ui, app_ro, &o);
                                        }
                                        open_personal = self.personal_note(ui, app_ro);
                                        if self.set_src == Source::Own {
                                            proto_ui::edit_settings(ui, app_ro, &mut self.own_settings, !ro, &key, &self.conn.parent);
                                        } else {
                                            let mut view = self.shown_settings(app_ro);
                                            proto_ui::edit_settings(ui, app_ro, &mut view, false, &key, &self.conn.parent);
                                        }
                                    });
                                }
                                2 => {
                                    proto_ui::set_detect_url(ui.ctx(), &key, &self.conn.target);
                                    if let Some(o) = self.cred_origin(app_ro) {
                                        proto_ui::origin_row(ui, app_ro, &o);
                                    }
                                    egui::ScrollArea::vertical().id_salt((&key, "cred_scroll")).auto_shrink([false, false]).show(ui, |ui| {
                                        if self.cred_src == Source::Own {
                                            proto_ui::edit_credential(ui, app_ro, &mut self.own_cred, !ro, &key, &self.conn.parent);
                                        } else if self.conn.protocol == Protocol::Web {
                                            let view = self.shown_cred(app_ro);
                                            proto_ui::web_form_override(ui, app_ro, view, &mut self.conn.additional.web_form, !ro, &key, &self.conn.parent);
                                        } else {
                                            let mut view = self.shown_cred(app_ro);
                                            proto_ui::edit_credential(ui, app_ro, &mut view, false, &key, &self.conn.parent);
                                        }
                                    });
                                }
                                // Gesperrt wird erst innerhalb der Listen, damit sie scrollen
                                3 => {
                                    if self.ui_extra(ui, app_ro, !ro) {
                                        act = Act::Mac;
                                    }
                                }
                                4 => {
                                    egui::ScrollArea::vertical().id_salt((&key, "apps_page")).auto_shrink([false, false]).show(ui, |ui| self.ui_apps(ui, app_ro, !ro, page_h));
                                }
                                _ => self.desc.ui(ui, !ro),
                            }
                        });
                    });
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if !ro {
                    let still = !self.saving.shown();
                    if ui_util::icon_button(ui, Glyph::Palette, t("Farbe", "Color"), still).clicked() {
                        open_color = !busy;
                    }
                    if ui.add_enabled_ui(still, |ui| proto_ui::icon_id_button(ui, app_ro, &self.conn.icon, t("Icon", "Icon"))).inner.clicked() {
                        open_icon = !busy;
                    }
                }
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                ui.painter().rect_filled(r, 2.0, ui_util::color_from_argb(self.conn.color));
                ui.painter().rect_stroke(r, 2.0, egui::Stroke::new(1.0, app_ro.pal.border), egui::StrokeKind::Inside);
                if ro {
                    if ui_util::read_only_footer(ui) {
                        act = Act::Cancel;
                    }
                    return;
                }
                ui_util::footer_right(ui, |ui| {
                    let (s, c) = saving::save_buttons(ui, app_ro, &self.saving);
                    if s {
                        act = Act::Save;
                    }
                    if c {
                        act = Act::Cancel;
                    }
                    saving::save_note(ui, app_ro, &self.saving);
                });
            });
        });
        if open_color {
            self.color_dlg = Some(ColorDialog::new(&self.key, self.conn.color));
        }
        if open_icon {
            self.icon_dlg = Some(IconPicker::new(&self.key, &self.conn.icon));
        }
        if open_personal {
            crate::dialogs::rdp_exception::open(app, &self.conn.id);
        }
        if let Some(d) = &mut self.color_dlg {
            if let Some(r) = d.show(ctx) {
                if let Some(c) = r {
                    self.conn.color = ui_util::argb_from_color(c);
                }
                self.color_dlg = None;
            }
        }
        if let Some(d) = &mut self.icon_dlg {
            if let Some(r) = d.show(ctx, app) {
                if let Some(id) = r {
                    self.conn.icon = id;
                }
                self.icon_dlg = None;
            }
        }
        let cancel = matches!(act, Act::Cancel);
        if busy && (!open || cancel) {
            // Zurück zum Bearbeiten; lädt es schon hoch oder ist es gerade fertig, bleibt es dabei
            if app.cancel_saving(&mut self.saving) {
                return true;
            }
            open = true;
            act = Act::None;
        }
        match act {
            Act::None => {}
            Act::Proto(p) => self.set_protocol(app, p),
            Act::Mac => {
                let job: MacJob = Arc::new(Mutex::new(None));
                let slot = job.clone();
                let target = self.conn.target.trim().to_string();
                let ctx2 = ctx.clone();
                std::thread::spawn(move || {
                    let r = crate::winutil::resolve_mac(&target);
                    if let Ok(mut g) = slot.lock() {
                        *g = Some(r);
                    }
                    ctx2.request_repaint();
                });
                self.mac_job = Some(job);
            }
            // "Schließen": nach einem Abbruch der Verbindung stehen hier noch Eingaben
            Act::Cancel if ro => open = false,
            Act::Cancel => return false,
            // Ohne Recht gibt es keinen Knopf dafür; auch sonst nie speichern
            Act::Save if ro => return false,
            Act::Save => match self.validate(app) {
                Ok(()) => {
                    self.color_dlg = None;
                    self.icon_dlg = None;
                    let what = self.conn.name.trim().to_string();
                    app.begin_saving(&mut self.saving, &what);
                }
                Err(e) => app.error(title, &e),
            },
        }
        match app.drive_dialog(self, |d| &mut d.saving, Self::save_in) {
            Some(Ok(name)) => {
                self.saved(app, name);
                return false;
            }
            Some(Err(e)) => app.error(title, &e),
            None => {}
        }
        open || self.guard.keep_open(app, title, self.edited() != self.guard.opened)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    /// Der Foto-Haken schreibt nur in die Demo-Datenbank.
    #[test]
    fn demo_personal_note_only_in_demo() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-t5-rdpnote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        app.save_conn(c);
        let dialogs = app.new_dialogs.len();
        demo_personal_note(&mut app);
        assert!(app.prefs.rdp_default.is_empty() && app.db.file().unwrap().own_prefs().rdp_default.is_empty(), "nichts geschrieben");
        assert_eq!(app.new_dialogs.len(), dialogs, "kein Dialog");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
        drop(_g);
        let (_g, mut app) = crate::testutil::demo_app("t5-rdpnote", None);
        demo_personal_note(&mut app);
        assert!(app.prefs.rdp_default.window.is_some(), "in der Demo gesetzt");
    }

    /// Alle Texte eines Dialogs, nach ein paar Bildern.
    fn texts(app: &mut App, d: &mut dyn DialogView) -> Vec<String> {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut nodes = Vec::new();
        for _ in 0..4 {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 800.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                d.show(ui.ctx(), app);
            });
            out.textures_delta.clear();
            if let Some(u) = out.platform_output.accesskit_update {
                nodes = u.nodes;
            }
        }
        nodes.iter().filter_map(|(_, n)| n.label().or_else(|| n.value()).map(|l| l.to_string())).collect()
    }

    /// Neue Verbindung und neuer Ordner sagen, wo sie landen: in der Wurzel, im Unterordner und im
    /// persönlichen Bereich (der wie im Baum mit sich selbst beginnt). Beim Bearbeiten: wo sie liegen.
    #[test]
    fn dialogs_show_the_target_folder() {
        let (_g, mut app) = crate::testutil::demo_app("place-row", None);
        let has = |v: &[String], a: &str| v.iter().any(|x| x == a);
        let rz = app.folders.iter().find(|f| f.name == "Rechenzentrum").map(|f| f.id.clone()).expect("Ordner der Demo");
        let mut sub = Folder::new(&rz, "Nord");
        sub.sorting = 1;
        let sub_id = sub.id.clone();
        app.save_folder(sub);
        let area = app.personal.clone().expect("persönlicher Bereich der Demo");
        let mine = app.folder(&area).unwrap().name.clone();
        for (folder, want) in [(ROOT_FOLDER.to_string(), "Verbindungen".to_string()), (sub_id, "Verbindungen > Rechenzentrum > Nord".into()), (area, mine)] {
            open_new(&mut app, &folder, None);
            crate::dialogs::folder_edit::open_new(&mut app, &folder);
            for mut d in std::mem::take(&mut app.new_dialogs) {
                let seen = texts(&mut app, d.as_mut());
                assert!(has(&seen, "Wird angelegt in:") && has(&seen, &want), "{want}: {seen:?}");
            }
        }
        let id = app.conns.iter().find(|c| same_id(&c.parent, &rz)).map(|c| c.id.clone()).expect("Verbindung im Ordner");
        open_edit(&mut app, &id);
        let mut d = app.new_dialogs.pop().unwrap();
        let seen = texts(&mut app, d.as_mut());
        assert!(has(&seen, "Liegt in:") && has(&seen, "Verbindungen > Rechenzentrum"), "{seen:?}");
    }

    /// Herkunft: "Erben" nennt Gruppeneinstellung und Ordner, auf den Reitern ebenso; umgestellt
    /// auf eigene Werte fällt die Zeile weg. Ohne Vorgabe steht da, was dann gilt. Geerbte
    /// Programme stehen mit ihrem Ordner in der Liste.
    #[test]
    fn dialog_names_the_origin() {
        let (_g, mut app) = crate::testutil::demo_app("origin", None);
        let has = |v: &[String], a: &str| v.iter().any(|x| x.contains(a));
        let w11 = app.conns.iter().find(|c| same_id(&c.parent, ROOT_FOLDER)).cloned().unwrap();
        let mut d = ConnEdit::new(&app, w11, false);
        let seen = texts(&mut app, &mut d);
        assert!(has(&seen, "es gelten die Standardwerte"), "{seen:?}");
        demo_inherit(&mut app, false);
        app.new_dialogs.clear();
        let dc = app.conns.iter().find(|c| c.name == "DC-01").cloned().unwrap();
        let mut d = ConnEdit::new(&app, dc, false);
        let seen = texts(&mut app, &mut d);
        for s in ["\"RZ-Admin\"", "Verbindungen > Rechenzentrum", "\"RDP Standard\""] {
            assert!(has(&seen, s), "{s}: {seen:?}");
        }
        for (tab, name) in [(1, "\"RDP Standard\""), (2, "\"RZ-Admin\"")] {
            d.tab = tab;
            let seen = texts(&mut app, &mut d);
            assert!(has(&seen, "Geerbt:") && has(&seen, name), "{tab}: {seen:?}");
        }
        d.tab = 4;
        assert!(has(&texts(&mut app, &mut d), "VPN verbinden, Verbindungen"));
        assert!(d.conn.apps_before.is_empty(), "nur angezeigt");
        d.tab = 2;
        d.cred_src = Source::Own;
        assert!(!has(&texts(&mut app, &mut d), "Geerbt:"), "eigene Werte");
        // Der Ordner selbst: erbt die Einstellungen, seine eigenen Anmeldedaten gehen vor
        crate::dialogs::folder_edit::demo_inherit(&mut app, &d.conn.parent);
        let mut f = app.new_dialogs.pop().unwrap();
        assert!(has(&texts(&mut app, f.as_mut()), "RDP Standard, RDP Verbindung, Verbindungen"));
        crate::dialogs::folder_edit::demo_inherit(&mut app, ROOT_FOLDER);
        let mut root = app.new_dialogs.pop().unwrap();
        assert!(!has(&texts(&mut app, root.as_mut()), ", Verbindungen"), "die Wurzel erbt nichts");
    }

    /// Mit greifendem persönlichem Standard steht der Hinweis über den (gemeinsamen) Einstellungen,
    /// samt Knopf, der den Ausnahme-Dialog öffnet.
    #[test]
    fn conn_edit_shows_personal_note() {
        let (_g, mut app) = crate::testutil::demo_app("t5-connedit", None);
        let c = app.conns.iter().find(|c| !c.deleted && c.protocol == Protocol::Rdp).cloned().expect("RDP-Verbindung");
        let shared = app.effective_settings(&c);
        let vals = crate::rdp_personal::WindowVals { display: RdpDisplay::Tab, resolution: "800x600".into(), ..Default::default() };
        app.set_rdp_default(crate::rdp_personal::RdpDefault { window: Some(vals), ..Default::default() }).unwrap();
        let note = app.personal_rdp_note(&c).expect("Standard greift");
        assert_eq!(app.effective_settings(&c), shared, "gemeinsame Werte unverändert");
        let mut d = ConnEdit::new(&app, c.clone(), false);
        d.tab = 1;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let raw = || egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 800.0))), ..Default::default() };
        // Ein Fenster erscheint erst nach dem Größenbild: ein paar Bilder laufen lassen
        let mut nodes = Vec::new();
        for _ in 0..4 {
            let mut out = ctx.run_ui(raw(), |ui| {
                d.show(ui.ctx(), &mut app);
            });
            out.textures_delta.clear();
            if let Some(u) = out.platform_output.accesskit_update {
                nodes = u.nodes;
            }
        }
        let label = |n: &egui::accesskit::Node| n.label().or_else(|| n.value()).map(|l| l.to_string());
        assert!(nodes.iter().any(|(_, n)| label(n).as_deref() == Some(note.as_str())), "Hinweis steht im Dialog");
        let btn = nodes.iter().find(|(_, n)| label(n).as_deref() == Some("Meine Anzeige...")).map(|(id, _)| *id).expect("Knopf");
        assert!(app.new_dialogs.is_empty());
        let mut r = raw();
        r.events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Click,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: btn,
            data: None,
        }));
        ctx.run_ui(r, |ui| {
            d.show(ui.ctx(), &mut app);
        });
        assert_eq!(app.new_dialogs.len(), 1, "Ausnahme-Dialog geöffnet");
    }

    /// Eigene Anmeldedaten und Einstellungen bekommen den Bereich des Ordners ihrer Verbindung:
    /// neue im geschützten Ordner, und alte aus der Wurzel holt das nächste Speichern dorthin.
    /// Ein Nicht-Mitglied kann sie danach nicht lesen.
    #[test]
    fn own_credentials_get_folder_scope() {
        let (_g, mut app) = crate::testutil::demo_app("connedit", None);
        let rz = crate::testutil::demo_protected(&app).expect("geschützter Ordner der Demo");
        // Neue Verbindung im Ordner mit eigenen Anmeldedaten und Einstellungen
        let mut d = ConnEdit::new(&app, Connection::new(&rz.id, Protocol::Rdp), true);
        d.conn.name = "Neu im RZ".into();
        d.conn.target = "srv-neu".into();
        d.cred_src = Source::Own;
        d.set_src = Source::Own;
        d.own_cred.username = "rz-user".into();
        d.own_cred.password = "rz-geheim".into();
        d.own_cred.extra.save_password = true;
        d.validate(&app).unwrap();
        d.save(&mut app).unwrap();
        assert!(app.new_dialogs.is_empty(), "gespeichert");
        app.reload_all();
        let c = app.conns.iter().find(|c| c.name == "Neu im RZ").cloned().expect("Verbindung");
        let cred = app.cred(c.credential.as_deref().unwrap()).cloned().expect("eigene Anmeldedaten");
        let prof = app.profile(c.setting.as_deref().unwrap()).cloned().expect("eigene Einstellungen");
        assert!(!cred.is_group && same_id(&cred.scope, &rz.id), "Anmeldedaten: {}", cred.scope);
        assert!(!prof.is_group && same_id(&prof.scope, &rz.id), "Einstellungen: {}", prof.scope);
        assert_eq!(app.cred_source(&c), Source::Own);
        // Altbestand: eigene Anmeldedaten einer Verbindung im Ordner noch in der Wurzel
        let mut old = Credential::new(Protocol::Rdp, false);
        old.username = "alt".into();
        app.save_cred(old.clone());
        let mut dc = app.conns.iter().find(|c| same_id(&c.parent, &rz.id) && c.name == "DC-01").cloned().unwrap();
        dc.credential = Some(old.id.clone());
        app.save_conn(dc.clone());
        assert!(app.cred(&old.id).is_some_and(|c| same_id(&c.scope, ROOT_FOLDER)));
        let mut d = ConnEdit::new(&app, dc, false);
        assert_eq!(d.cred_src, Source::Own);
        d.save(&mut app).unwrap();
        app.reload_all();
        assert!(app.cred(&old.id).is_some_and(|c| same_id(&c.scope, &rz.id)), "beim Speichern in den Bereich geholt");
        // In der Wurzel: Bereich ist der Wurzelordner
        let mut d = ConnEdit::new(&app, Connection::new(ROOT_FOLDER, Protocol::Rdp), true);
        d.conn.name = "Neu draußen".into();
        d.conn.target = "srv-draussen".into();
        d.cred_src = Source::Own;
        d.save(&mut app).unwrap();
        let c = app.conns.iter().find(|c| c.name == "Neu draußen").cloned().unwrap();
        assert!(app.cred(c.credential.as_deref().unwrap()).is_some_and(|c| same_id(&c.scope, ROOT_FOLDER)));
        // Ein Nicht-Mitglied liest nichts davon
        let leser = app.demo_store_as("leser").expect("leser");
        let ids: Vec<String> = leser.load_credentials().into_iter().map(|c| c.id.to_lowercase()).chain(leser.load_settings().into_iter().map(|p| p.id.to_lowercase())).collect();
        for id in [&cred.id, &prof.id, &old.id] {
            assert!(!ids.contains(&id.to_lowercase()), "Leser liest {id}");
        }
        assert!(ids.contains(&c.credential.clone().unwrap().to_lowercase()), "Gegenprobe: Wurzel lesbar");
    }

    /// Eine Gruppenauswahl mit langem Namen samt Ordnerpfad lässt das Fenster nicht wachsen:
    /// über viele Bilder bleibt es gleich groß (früher wuchs es Bild für Bild weiter).
    #[test]
    fn long_group_name_keeps_window_size() {
        let (_g, mut app) = crate::testutil::demo_app("connedit3", None);
        let rz = crate::testutil::demo_protected(&app).expect("geschützter Ordner der Demo");
        let mut cred = Credential::new(Protocol::Web, true);
        cred.name = "QNAP-Nas mit einem recht langen Namen für die Auswahl".into();
        cred.scope = rz.id.clone();
        app.save_cred(cred.clone());
        let mut c = Connection::new(&rz.id, Protocol::Web);
        c.name = "NAS - Web".into();
        c.target = "https://nas.example.invalid".into();
        c.credential = Some(cred.id.clone());
        app.save_conn(c.clone());
        let d = ConnEdit::new(&app, c, false);
        assert_eq!(d.cred_src, Source::Group);
        let key = d.key.clone();
        app.open_dialog(Box::new(d));
        let ctx = app.ctx.clone();
        let mut sizes = Vec::new();
        for _ in 0..12 {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 1000.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| app.run_dialogs(ui.ctx()));
            out.textures_delta.clear();
            // Der Dialog erscheint erst ab dem zweiten Bild (neue Dialoge kommen am Ende eines Bilds dazu)
            if let Some(r) = ctx.memory(|m| m.area_rect(egui::Id::new(&key))) {
                sizes.push(r.size());
            }
        }
        assert!(sizes.len() >= 10, "Fenster nicht gezeichnet: {sizes:?}");
        let last = sizes[sizes.len() - 1];
        assert!(sizes[4..].iter().all(|s| (s.y - last.y).abs() < 0.5), "Fenster wächst: {sizes:?}");
        assert!(last.y < 700.0, "Fenster höher als vorgesehen: {last:?}");
    }

    /// Verschieben nur über die Kopfleiste: Ziehen im Fenster lässt es stehen, Ziehen an der
    /// Kopfleiste verschiebt es um genau die Mausbewegung.
    #[test]
    fn window_moves_only_by_caption() {
        let (_g, mut app) = crate::testutil::demo_app("connedit4", None);
        let c = app.conns.iter().find(|c| !c.deleted).cloned().unwrap();
        let d = ConnEdit::new(&app, c, false);
        let key = d.key.clone();
        app.open_dialog(Box::new(d));
        let ctx = app.ctx.clone();
        let mut frame = |app: &mut App, events: Vec<egui::Event>| {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 1000.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| app.run_dialogs(ui.ctx()));
            out.textures_delta.clear();
            ctx.memory(|m| m.area_rect(egui::Id::new(&key)))
        };
        let mut drag = |app: &mut App, from: egui::Pos2, by: egui::Vec2| {
            let press = |p, pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            frame(app, vec![egui::Event::PointerMoved(from)]);
            frame(app, vec![press(from, true)]);
            for i in 1..=4 {
                frame(app, vec![egui::Event::PointerMoved(from + by * (i as f32 / 4.0))]);
            }
            frame(app, vec![press(from + by, false)]);
            frame(app, Vec::new()).expect("Fenster")
        };
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let start = frame(&mut app, Vec::new()).expect("Fenster");
        // Ins Leere unten in der Liste "Verbindungsart" greifen und ziehen
        let body = drag(&mut app, egui::pos2(start.left() + 100.0, start.bottom() - 120.0), egui::vec2(60.0, 40.0));
        assert_eq!(body.min, start.min, "Ziehen im Fenster verschiebt es nicht");
        // An der Kopfleiste ziehen
        let moved = drag(&mut app, egui::pos2(start.left() + 200.0, start.top() + 15.0), egui::vec2(60.0, 40.0));
        assert!((moved.min - start.min - egui::vec2(60.0, 40.0)).length() < 1.5, "Kopfleiste verschiebt: {start:?} -> {moved:?}");
    }

    /// Gruppenauswahl außerhalb des Bereichs der Verbindung lässt sich nicht speichern.
    #[test]
    fn group_outside_scope_is_refused() {
        let (_g, app) = crate::testutil::demo_app("connedit2", None);
        let rz = crate::testutil::demo_protected(&app).expect("geschützter Ordner der Demo");
        let rz_cred = app.creds.iter().find(|c| same_id(&c.scope, &rz.id)).cloned().unwrap();
        let w11 = app.conns.iter().find(|c| c.name == "W11-PC").cloned().unwrap();
        let mut d = ConnEdit::new(&app, w11, false);
        d.cred_src = Source::Group;
        d.group_cred = Some(rz_cred.id.clone());
        assert!(d.validate(&app).is_err());
        let dc = app.conns.iter().find(|c| same_id(&c.parent, &rz.id)).cloned().unwrap();
        let mut d = ConnEdit::new(&app, dc, false);
        d.cred_src = Source::Group;
        d.group_cred = Some(rz_cred.id.clone());
        assert!(d.validate(&app).is_ok());
    }

    /// Lehnt der Speicher ab, bleibt alles beim Alten: kein halber Vorgang, kein Eintrag im Logbuch,
    /// der Dialog behält die Eingaben.
    #[test]
    fn failed_save_keeps_dialog_and_data() {
        let (_g, mut app) = crate::testutil::demo_app("connfail", Some("leser"));
        let (conns, creds, log) = (app.conns.len(), app.creds.len(), app.status.clone());
        let mut d = ConnEdit::new(&app, Connection::new(ROOT_FOLDER, Protocol::Rdp), true);
        d.conn.name = "Darf nicht".into();
        d.conn.target = "srv".into();
        d.cred_src = Source::Own;
        d.own_cred.password = "geheim".into();
        assert!(d.save(&mut app).is_err());
        assert_eq!((app.conns.len(), app.creds.len()), (conns, creds));
        assert_eq!(app.status.clone(), log, "nichts als angelegt vermerkt");
        assert_eq!(d.own_cred.password, "geheim");
    }

    /// Während der Dialog offen ist, ändert ein anderer PC denselben Eintrag: verschiedene Felder
    /// kommen zusammen, dasselbe Feld fragt nach, Gelöschtes lebt nicht wieder auf.
    #[test]
    fn save_merges_changes_made_meanwhile() {
        let (_g, mut app) = crate::testutil::demo_app("connmerge", None);
        let id = app.conns.iter().find(|c| c.name == "W11-PC").unwrap().id.clone();
        let other = |app: &mut App, f: &dyn Fn(&mut Connection)| {
            let mut c = app.conn(&id).cloned().unwrap();
            f(&mut c);
            assert!(app.save_conn(c));
        };
        let mut d = ConnEdit::new(&app, app.conn(&id).cloned().unwrap(), false);
        d.conn.target = "neu.example.invalid".into();
        other(&mut app, &|c| c.name = "Umbenannt".into());
        d.save(&mut app).unwrap();
        let c = app.conn(&id).cloned().unwrap();
        assert_eq!((c.name.as_str(), c.target.as_str()), ("Umbenannt", "neu.example.invalid"));
        // Dasselbe Feld: erst die Rückfrage, noch einmal speichern überschreibt
        let mut d = ConnEdit::new(&app, c, false);
        d.conn.name = "Meiner".into();
        other(&mut app, &|c| c.name = "Seiner".into());
        let e = d.save(&mut app).unwrap_err();
        assert!(e.contains("Noch einmal speichern"), "{e}");
        assert_eq!(app.conn(&id).unwrap().name, "Seiner");
        d.save(&mut app).unwrap();
        assert_eq!(app.conn(&id).unwrap().name, "Meiner");
        // Gelöscht
        let mut d = ConnEdit::new(&app, app.conn(&id).cloned().unwrap(), false);
        d.conn.target = "x".into();
        other(&mut app, &|c| c.deleted = true);
        assert!(d.save(&mut app).is_err());
        assert!(app.conn(&id).unwrap().deleted, "bleibt gelöscht");
    }

    /// Zwei Seiten mit derselben Gruppe: eine überstimmt nur die Formularfelder, Benutzer, Kennwort und
    /// OTP kommen weiter aus der Gruppe. Mit eigenen Anmeldedaten fällt die Überstimmung weg.
    #[test]
    fn web_form_overrides_the_group() {
        let (_g, mut app) = crate::testutil::demo_app("webform", None);
        let mut cred = Credential::new(Protocol::Web, true);
        cred.name = "Portale".into();
        cred.username = "admin".into();
        cred.password = "geheim-1".into();
        cred.extra.otp_secret = "JBSWY3DPEHPK3PXP".into();
        cred.extra.web_user_element = "gruppe-user".into();
        app.save_cred(cred.clone());
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
        c.name = "Seite A".into();
        c.target = "https://a.example.invalid".into();
        c.credential = Some(cred.id.clone());
        assert!(!serde_json::to_string(&c.additional).unwrap().contains("web_form"), "ohne Überstimmung wie bisher gespeichert");
        app.save_conn(c.clone());
        let mut b = c.clone();
        (b.id, b.name) = (new_id(), "Seite B".into());
        let mut d = ConnEdit::new(&app, b.clone(), true);
        (d.cred_src, d.group_cred) = (Source::Group, Some(cred.id.clone()));
        d.conn.additional.web_form = Some(WebForm { user_element: "seite-user".into(), auto_submit: true, ..WebForm::of(&cred.extra) });
        d.save_in(&mut app).unwrap();
        app.reload_all();
        let spec = |app: &App, id: &str, with: Option<&Credential>| app.build_spec(&app.conn(id).cloned().unwrap(), with);
        let (sa, sb) = (spec(&app, &c.id, None), spec(&app, &b.id, None));
        assert_eq!((sa.cred_extra.web_user_element.as_str(), sa.cred_extra.web_auto_submit), ("gruppe-user", false));
        assert_eq!((sb.cred_extra.web_user_element.as_str(), sb.cred_extra.web_auto_submit), ("seite-user", true));
        assert_eq!((sb.username.as_str(), sb.password.as_str(), sb.cred_extra.otp_secret.as_str()), ("admin", "geheim-1", "JBSWY3DPEHPK3PXP"));
        // "Verbinden mit" einer anderen Anmeldung: die Felder der Seite bleiben
        let mut other = Credential::new(Protocol::Web, false);
        other.username = "gast".into();
        let s = spec(&app, &b.id, Some(&other));
        assert_eq!((s.username.as_str(), s.cred_extra.web_user_element.as_str()), ("gast", "seite-user"));
        // Kennwort der Gruppe geändert: gilt auf beiden Seiten
        cred.password = "geheim-2".into();
        app.save_cred(cred.clone());
        assert_eq!(spec(&app, &b.id, None).password, "geheim-2");
        // Auf eigene Anmeldedaten umgestellt
        let mut d = ConnEdit::new(&app, app.conn(&b.id).cloned().unwrap(), false);
        d.cred_src = Source::Own;
        d.own_cred.username = "eigen".into();
        d.save_in(&mut app).unwrap();
        assert!(app.conn(&b.id).unwrap().additional.web_form.is_none());
        assert_eq!(spec(&app, &b.id, None).username, "eigen");
    }

    /// Reiter Anmeldedaten: der Haken übernimmt die Felder der Gruppe als Anfang und macht sie bedienbar,
    /// ohne Haken gelten wieder die der Gruppe. Ein Leser kann ihn nicht setzen.
    #[test]
    fn web_form_switch() {
        use crate::app::tests::{click_on, item_disabled, ui_frame};
        let own = t("Eigene Formularfelder für diese Verbindung", "Own form fields for this connection");
        let auto = t("Automatisch bestätigen (Enter)", "Submit automatically (Enter)");
        for (who, reader) in [(None, false), (Some("leser"), true)] {
            let (_g, mut app) = crate::testutil::demo_app("webswitch", who);
            let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
            c.name = "Seite".into();
            let mut d = ConnEdit::new(&app, c, false);
            d.tab = 2;
            app.dialogs.clear();
            app.open_dialog(Box::new(d));
            for _ in 0..3 {
                ui_frame(&mut app, Vec::new());
            }
            let items = ui_frame(&mut app, Vec::new());
            assert_eq!((item_disabled(&items, own), item_disabled(&items, auto)), (Some(reader), Some(true)), "{who:?}: {items:?}");
            if reader {
                continue;
            }
            click_on(&mut app, own, egui::PointerButton::Primary);
            let items = ui_frame(&mut app, Vec::new());
            assert_eq!(item_disabled(&items, auto), Some(false), "bedienbar");
            click_on(&mut app, own, egui::PointerButton::Primary);
            let items = ui_frame(&mut app, Vec::new());
            assert_eq!(item_disabled(&items, auto), Some(true), "wieder wie die Gruppe");
        }
    }

    /// Von eigenen Anmeldedaten auf "Erben": der eigene Eintrag geht im selben Vorgang mit.
    #[test]
    fn unused_own_credentials_are_removed() {
        let (_g, mut app) = crate::testutil::demo_app("connorphan", None);
        let mut d = ConnEdit::new(&app, Connection::new(ROOT_FOLDER, Protocol::Rdp), true);
        d.conn.name = "Eigen".into();
        d.conn.target = "srv".into();
        d.cred_src = Source::Own;
        d.save(&mut app).unwrap();
        let c = app.conns.iter().find(|c| c.name == "Eigen").cloned().unwrap();
        let cred = c.credential.clone().unwrap();
        let mut d = ConnEdit::new(&app, c, false);
        d.cred_src = Source::Inherit;
        d.save(&mut app).unwrap();
        app.reload_all();
        assert!(app.cred(&cred).is_none());
        assert!(app.conns.iter().find(|c| c.name == "Eigen").unwrap().credential.is_none());
    }

    /// Auf einem kleinen Bildschirm (Laptop mit 150 %) bleibt "Speichern" auf jedem Reiter zu sehen.
    #[test]
    fn save_button_visible_on_small_screens() {
        let (_g, mut app) = crate::testutil::demo_app("connsmall", None);
        for (w, h) in [(1280.0, 560.0), (800.0, 600.0)] {
            for tab in 0..6 {
                let c = app.conns.iter().find(|c| !c.deleted).cloned().unwrap();
                let mut d = ConnEdit::new(&app, c, false);
                (d.tab, d.cred_src, d.set_src) = (tab, Source::Own, Source::Own);
                let ctx = egui::Context::default();
                ctx.enable_accesskit();
                let mut bottom = None;
                for _ in 0..6 {
                    let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h))), ..Default::default() };
                    let mut out = ctx.run_ui(raw, |ui| {
                        d.show(ui.ctx(), &mut app);
                    });
                    out.textures_delta.clear();
                    if let Some(u) = out.platform_output.accesskit_update {
                        bottom = u.nodes.iter().find(|(_, n)| n.label() == Some("Speichern")).and_then(|(_, n)| n.bounds()).map(|b| b.y1);
                    }
                }
                let b = bottom.expect("Knopf Speichern");
                assert!(b <= h as f64, "{w}x{h}, Reiter {tab}: Speichern endet bei {b}");
            }
        }
    }

    /// Hin und her zwischen den Verbindungsarten verwirft nichts Eingetipptes.
    #[test]
    fn switching_protocol_keeps_input() {
        let (_g, app) = crate::testutil::demo_app("connproto", None);
        let mut d = ConnEdit::new(&app, Connection::new(ROOT_FOLDER, Protocol::Rdp), true);
        d.cred_src = Source::Own;
        d.own_cred.username = "admin".into();
        if let ProtoSettings::Rdp(r) = &mut d.own_settings {
            r.resolution = "1234x567".into();
        }
        d.set_protocol(&app, Protocol::Web);
        assert_eq!(d.own_cred.username, "admin");
        d.set_protocol(&app, Protocol::Rdp);
        assert!(matches!(&d.own_settings, ProtoSettings::Rdp(r) if r.resolution == "1234x567"));
    }

    #[test]
    fn mac_check() {
        for ok in ["00:11:22:33:44:55", "00-11-22-aa-BB-cc", "001122334455"] {
            assert!(valid_mac(ok), "{ok}");
        }
        for bad in ["00:11:22:33:44", "00:11:22:33:44:5g", "server01"] {
            assert!(!valid_mac(bad), "{bad}");
        }
    }
    /// An einer Datenbank auf dem Server: offen bis zur Bestätigung, abbrechen, Ausfall, Doppelklick.
    #[test]
    fn saves_in_background() {
        let (mut app, mut srv, _g) = crate::saving::tests::online();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "Alt".into();
        c.target = "srv".into();
        app.save_conn(c.clone());
        let id = c.id.clone();
        crate::saving::tests::dialog_flow(
            &mut app,
            &mut srv,
            true,
            t("Speichern", "Save"),
            |app| {
                let mut d = ConnEdit::new(app, c.clone(), false);
                d.conn.name = "Neu".into();
                d.cred_src = Source::Own;
                Box::new(d)
            },
            |app| app.conn(&id).is_some_and(|c| c.name == "Neu" && c.credential.is_some()),
        );
    }

    /// Während des Wartens löscht ein anderer PC den Eintrag: Meldung, der Dialog bleibt offen.
    #[test]
    fn entry_deleted_meanwhile() {
        use crate::saving::tests::{frames_until, hold, messages, online};
        let (mut app, srv, _g) = online();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "Alt".into();
        c.target = "srv".into();
        app.save_conn(c.clone());
        let other = srv.other_pc();
        let mut d = ConnEdit::new(&app, c.clone(), false);
        d.conn.name = "Neu".into();
        app.open_dialog(Box::new(d));
        let go = hold(&app, false);
        crate::app::tests::click_on(&mut app, "Speichern", egui::PointerButton::Primary);
        app.pump_saves();
        other.delete_connection_hard(&c.id).unwrap();
        drop(go);
        frames_until(&mut app, |a, _| !a.saving_busy());
        crate::app::tests::ui_frame(&mut app, Vec::new());
        assert_eq!(messages(&mut app), [crate::dbfile::merge::gone_text()]);
        assert_eq!(app.dialogs.len(), 2, "Dialog und Meldung");
        assert!(app.conn(&c.id).is_none());
    }
}
