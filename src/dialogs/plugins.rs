use crate::app::{App, DialogView};
use crate::i18n::{t, tk};
use crate::model::Plugin;
use crate::ui_util;
use egui::vec2;

/// Optionen > Plugins
pub fn open(app: &mut App) {
    let on = app.db.enabled_plugins();
    let enabled = Plugin::ALL.iter().map(|p| on.iter().any(|f| f.eq_ignore_ascii_case(p.file()))).collect();
    app.open_dialog(Box::new(PluginsDlg { enabled, selected: 0 }));
}

struct PluginsDlg {
    enabled: Vec<bool>,
    selected: usize,
}

impl DialogView for PluginsDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut open = true;
        let mut keep = true;
        let pal = app.pal;
        let mut ok = false;
        ui_util::dialog_window(ctx, "plugins_dlg", crate::icons::Glyph::Plugin, "Plugins", vec2(620.0, 300.0), &mut open, |ui| {
            ui_util::group_box(ui, t("Verfügbare Plugins", "Available plugins"), |ui| {
                ui.set_min_height(200.0);
                let w = ui_util::col_widths(ui.available_width(), &[3.0, 3.0, 1.2, 1.0]);
                let version = env!("CARGO_PKG_VERSION");
                let (name_h, desc_h, ver_h, act_h) = (t("Name", "Name"), t("Beschreibung", "Description"), "Version", t("Aktiviert", "Enabled"));
                ui_util::grid_header(ui, &pal, &[(name_h, w[0]), (desc_h, w[1]), (ver_h, w[2]), (act_h, w[3])]);
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, p) in Plugin::ALL.iter().enumerate() {
                    let cells = [(tk(p.key()).to_string(), w[0]), (tk(p.desc_key()).to_string(), w[1]), (version.to_string(), w[2]), (String::new(), w[3])];
                    let resp = ui_util::grid_row(ui, &pal, self.selected == i, &cells, &[(3, self.enabled[i])]);
                    if resp.clicked() {
                        self.selected = i;
                        // Klick in die Spalte "Aktiviert" schaltet um
                        if let Some(pos) = resp.interact_pointer_pos() {
                            let x0 = resp.rect.left() + 20.0 + w[0] + w[1] + w[2];
                            if pos.x >= x0 && pos.x <= x0 + w[3] {
                                self.enabled[i] = !self.enabled[i];
                            }
                        }
                    }
                    if resp.double_clicked() {
                        self.enabled[i] = !self.enabled[i];
                    }
                }
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.add_space(4.0);
            });
            ui.add_space(6.0);
            ui_util::footer_right(ui, |ui| {
                let (o, c) = ui_util::main_and_cancel(ui, "Ok", true, t("Abbrechen", "Cancel"));
                if o.clicked() {
                    ok = true;
                }
                if c.clicked() {
                    keep = false;
                }
            });
        });
        if ok {
            let files: Vec<String> = Plugin::ALL.iter().zip(&self.enabled).filter(|(_, on)| **on).map(|(p, _)| p.file().to_string()).collect();
            app.db.set_enabled_plugins(&files);
            app.log("Info", &format!("{} -> {}", t("Plugins gespeichert", "Plugins saved"), files.len()), "Remoteject.Plugins.Save");
            app.info("Plugins", t("Die Änderungen sind sofort wirksam.", "The changes take effect immediately."));
            keep = false;
        }
        keep && open
    }
}
