use crate::app::{App, DialogView, Tab};
use crate::i18n::{t, tk};
use crate::icons::Glyph;
use crate::model::*;
use crate::ui_util;

/// Feste GUIDs für "Fragen" / "Keine" in den Quick-Connect-Optionen.
pub const QC_TYPE_ASK: &str = "DA5458E7-E80A-43AB-A283-1EC0434A9527";
pub const QC_SETTING_ASK: &str = "B6BC5A4F-FA8F-4E69-A3DE-A0BB23C71F91";
pub const QC_SETTING_NONE: &str = "4112A275-9B1A-4590-BA8E-41990F67D756";
pub const QC_CRED_ASK: &str = "2D31EF65-3A9C-43E9-96B7-8236A3D42978";
pub const QC_CRED_NONE: &str = "3CFEFD23-41B9-4C8F-AB0A-CA995AE900C7";

/// Länge des Quick-Connect-Verlaufs.
/// Der Verlauf hält höchstens 20 Stücke der `;`-Liste; das leere Stück nach dem letzten `;` zählt
/// mit, es bleiben also 19 Ziele.
const HISTORY_MAX: usize = 20;

/// Verlauf, ältestes Ziel zuerst. Ein `;` in einem Ziel (Webadresse) steht als `%3B` in der Liste.
pub fn history(app: &App) -> Vec<String> {
    app.cfg_str("QuickConnectHistory").split(';').filter(|s| !s.is_empty()).map(|s| s.replace("%3B", ";")).collect()
}

/// Ziel hinten an den Verlauf hängen, ohne Prüfung auf Doppelte, älteste fallen vorne heraus.
pub fn add_history(app: &mut crate::app::App, target: &str) {
    let mut hist = history(app);
    hist.push(target.to_string());
    let keep = HISTORY_MAX - 1;
    if hist.len() > keep {
        hist.drain(..hist.len() - keep);
    }
    let list: String = hist.iter().map(|h| h.replace(';', "%3B") + ";").collect();
    app.set_cfg("QuickConnectHistory", &list);
}

/// Quick-Connect-Rückfrage (Typ/Einstellungen/Anmeldedaten "Fragen")
pub fn open(app: &mut App, target: &str) {
    let ty = app.cfg_str("QuickConnectType");
    let st = app.cfg_str("QuickConnectSettings");
    let cr = app.cfg_str("QuickConnectCredentials");
    let fixed_proto = Protocol::from_guid(&ty);
    let proto = fixed_proto.or_else(|| Protocol::from_guid(&app.cfg_str("DefaultProtocol"))).unwrap_or(Protocol::Rdp);
    let mut dlg = QuickDlg {
        target: target.trim().to_string(),
        ask_type: fixed_proto.is_none(),
        ask_setting: same_id(&st, QC_SETTING_ASK) || fixed_proto.is_none(),
        ask_cred: same_id(&cr, QC_CRED_ASK) || fixed_proto.is_none(),
        proto,
        setting: None,
        cred: None,
        cfg_setting: st,
        cfg_cred: cr,
    };
    // vorbelegen, wenn nicht gefragt wird
    if !dlg.ask_setting {
        dlg.setting = app.profile(&dlg.cfg_setting).filter(|p| p.protocol == proto).map(|p| p.id.clone());
    }
    if !dlg.ask_cred {
        dlg.cred = app.cred(&dlg.cfg_cred).filter(|c| c.protocol == proto).map(|c| c.id.clone());
    }
    app.open_dialog(Box::new(dlg));
}

/// Auswahl der Rückfrage (Einstellungen, Anmeldedaten), jeweils mit "Keine" vorn. Quick Connect
/// liegt in der Wurzel: angeboten wird nur, was dort im Bereich liegt.
pub(crate) fn choices(app: &App, proto: Protocol) -> (Vec<(Option<String>, String)>, Vec<(Option<String>, String)>) {
    let none = || vec![(None, t("Keine", "None").to_string())];
    let mut sets = none();
    sets.extend(app.profile_choices(Some(proto), ROOT_FOLDER).into_iter().map(|x| (Some(x.0), x.1)));
    let mut creds = none();
    creds.extend(app.cred_choices(Some(proto), ROOT_FOLDER).into_iter().map(|x| (Some(x.0), x.1)));
    (sets, creds)
}

struct QuickDlg {
    target: String,
    ask_type: bool,
    ask_setting: bool,
    ask_cred: bool,
    proto: Protocol,
    setting: Option<String>,
    cred: Option<String>,
    cfg_setting: String,
    cfg_cred: String,
}

impl DialogView for QuickDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut open = true;
        let mut keep = true;
        let mut connect = false;
        crate::ui_util::titled(ctx, egui::Window::new("Quick Connect")
            .id(egui::Id::unique("quick_connect_dlg"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .fixed_size(egui::vec2(340.0, 0.0))
            , Glyph::Connect, "Quick Connect", Some(&mut open), |ui| {
                ui_util::caption(ui, t("Ziel", "Target"));
                let r = ui_util::text_full(ui, &mut self.target, true);
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    connect = true;
                }
                if self.ask_type {
                    ui_util::caption(ui, t("Verbindungsart", "Connection type"));
                    let opts: Vec<(Protocol, String)> = Protocol::ALL.iter().map(|p| (*p, tk(p.label_key()).to_string())).collect();
                    let cw = ui.available_width();
                    if ui_util::combo(ui, "qc_dlg_type", cw, &mut self.proto, &opts) {
                        // Auswahl passt nicht mehr zum Protokoll
                        if self.setting.as_deref().and_then(|s| app.profile(s)).map(|p| p.protocol != self.proto).unwrap_or(false) {
                            self.setting = None;
                        }
                        if self.cred.as_deref().and_then(|s| app.cred(s)).map(|c| c.protocol != self.proto).unwrap_or(false) {
                            self.cred = None;
                        }
                        if !self.ask_setting {
                            self.setting = app.profile(&self.cfg_setting).filter(|p| p.protocol == self.proto).map(|p| p.id.clone());
                        }
                        if !self.ask_cred {
                            self.cred = app.cred(&self.cfg_cred).filter(|c| c.protocol == self.proto).map(|c| c.id.clone());
                        }
                    }
                }
                let (sets, creds) = choices(app, self.proto);
                if self.ask_setting {
                    ui_util::caption(ui, t("Einstellungen", "Settings"));
                    let cw = ui.available_width();
                    ui_util::combo(ui, "qc_dlg_setting", cw, &mut self.setting, &sets);
                }
                if self.ask_cred {
                    ui_util::caption(ui, t("Anmeldedaten", "Credentials"));
                    let cw = ui.available_width();
                    ui_util::combo(ui, "qc_dlg_cred", cw, &mut self.cred, &creds);
                }
                ui.add_space(8.0);
                ui.separator();
                ui_util::footer_right(ui, |ui| {
                    let r = ui_util::button_group(ui, &[(&Glyph::Connect, t("Verbinden", "Connect"), !self.target.trim().is_empty()), (&Glyph::Cancel, t("Abbrechen", "Cancel"), true)]);
                    if ui_util::why(r[0].clone(), ui_util::missing(&[(self.target.trim().is_empty(), t("Ziel", "Target"))]).as_deref()).clicked() {
                        connect = true;
                    }
                    if r[1].clicked() {
                        keep = false;
                    }
                });
            });
        if connect && !self.target.trim().is_empty() {
            let target = self.target.trim().to_string();
            app.quick_connect_with(&target, self.proto, self.setting.clone(), self.cred.clone());
            keep = false;
        }
        keep && open
    }
}

impl App {
    /// Quick Connect mit fest gewählter Art, Einstellung und Anmeldedaten.
    pub fn quick_connect_with(&mut self, target: &str, proto: Protocol, setting: Option<String>, cred: Option<String>) {
        let target = target.trim().to_string();
        if target.is_empty() {
            return;
        }
        let mut c = Connection::new(ROOT_FOLDER, proto);
        c.id = format!("QC-{}", new_id());
        c.name = format!("{}{}", self.cfg_str("QuickConnectLabel"), target);
        c.target = target.clone();
        if let Some(sid) = setting.filter(|s| self.profile(s).is_some()) {
            c.setting = Some(sid);
        }
        if let Some(cid) = cred.filter(|s| self.cred(s).is_some()) {
            c.credential = Some(cid);
        }
        add_history(self, &target);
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
            Err(e) => {
                self.log("Error", &format!("Quick Connect -> {}: {}", c.target, e), "Remoteject.QuickConnect");
                self.error("Quick Connect", &e);
            }
        }
    }

    /// Toolbar "Verbinden" neben dem Quick-Connect-Feld: fragt nach, wo die Optionen "Fragen"
    /// vorgeben, sonst wird direkt verbunden.
    pub fn quick_connect_dispatch(&mut self) {
        let target = self.quick.trim().to_string();
        if target.is_empty() {
            return;
        }
        let ty = self.cfg_str("QuickConnectType");
        let st = self.cfg_str("QuickConnectSettings");
        let cr = self.cfg_str("QuickConnectCredentials");
        let proto = Protocol::from_guid(&ty);
        let ask = proto.is_none() || same_id(&st, QC_SETTING_ASK) || same_id(&cr, QC_CRED_ASK);
        match proto {
            Some(p) if !ask => {
                let setting = self.profile(&st).filter(|x| x.protocol == p).map(|x| x.id.clone());
                let cred = self.cred(&cr).filter(|x| x.protocol == p).map(|x| x.id.clone());
                self.quick_connect_with(&target, p, setting, cred);
            }
            _ => open(self, &target),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ein Ziel mit `;` bleibt im Verlauf ein Eintrag.
    #[test]
    fn history_keeps_semicolon() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-qc-verlauf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let url = "https://portal.example.invalid/a;b=1?x=%20";
        add_history(&mut app, "srv1");
        add_history(&mut app, url);
        assert_eq!(history(&app), ["srv1", url]);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
