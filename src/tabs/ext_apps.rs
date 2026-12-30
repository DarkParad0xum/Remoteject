//! Externe Anwendungen (Optionen > Externe Anwendungen): Liste oben, Einstellungen unten,
//! Bearbeiten erst nach "Bearbeiten" oder "Neu".

use super::logbook::{check_cell, columns, head_cell, table, text_cell};
use crate::app::{App, TabView};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::model::ExtApp;
use crate::ui_util;
use egui::{vec2, Align, Layout, Stroke};

pub struct ExtAppsTab {
    selected: Option<i64>,
    form: ExtApp,
    editing: bool,
}

impl ExtAppsTab {
    pub fn new(app: &App) -> Self {
        let first = app.apps.first().cloned();
        Self { selected: first.as_ref().map(|a| a.id), form: first.unwrap_or_default(), editing: false }
    }

    fn select(&mut self, app: &App, id: i64) {
        if let Some(a) = app.app_by_id(id) {
            self.selected = Some(id);
            self.form = a.clone();
        }
    }

    fn save(&mut self, app: &mut App) {
        let mut a = self.form.clone();
        a.name = a.name.trim().to_string();
        a.path = a.path.trim().to_string();
        if a.name.is_empty() {
            app.error(t("Externe Anwendungen", "External applications"), t("Bitte einen Namen angeben.", "Please enter a name."));
            return;
        }
        if a.path.is_empty() {
            app.error(t("Externe Anwendungen", "External applications"), t("Bitte einen Pfad angeben.", "Please enter a path."));
            return;
        }
        if a.max_wait < a.min_wait {
            a.max_wait = a.min_wait;
        }
        // Zwei, die schon gleich heißen, bleiben änderbar, nur neu entsteht so ein Paar nicht
        let renamed = app.app_by_id(a.id).is_none_or(|old| !old.name.eq_ignore_ascii_case(&a.name));
        if renamed && app.apps.iter().any(|x| x.id != a.id && x.name.eq_ignore_ascii_case(&a.name)) {
            app.error(
                t("Externe Anwendungen", "External applications"),
                &tf("Eine Anwendung mit dem Namen \"{}\" ist bereits vorhanden.", "An application named \"{}\" already exists.", &[&a.name]),
            );
            return;
        }
        match app.db.save_app(&a) {
            Ok(id) => {
                app.apps = app.db.load_apps();
                self.editing = false;
                self.select(app, id);
                app.log("Info", &format!("{} -> {}", t("Anwendung gespeichert", "Application saved"), a.name), "Remoteject.Save");
            }
            Err(e) => {
                app.error(t("Externe Anwendungen", "External applications"), &e);
            }
        }
    }

    fn delete(&mut self, app: &mut App) {
        let Some(id) = self.selected else { return };
        let name = app.app_by_id(id).map(|a| a.name.clone()).unwrap_or_default();
        app.ask(
            t("Löschen", "Delete"),
            &tf("Soll die Anwendung \"{}\" gelöscht werden?", "Delete the application \"{}\"?", &[&name]),
            Box::new(move |app: &mut App| {
                let r = app.db.delete_app(id);
                if !app.store_err(r) {
                    return;
                }
                app.apps = app.db.load_apps();
                for c in app.conns.iter_mut() {
                    c.apps_before.retain(|x| *x != id);
                    c.apps_after.retain(|x| *x != id);
                }
                for f in app.folders.iter_mut() {
                    f.apps_before.retain(|x| *x != id);
                    f.apps_after.retain(|x| *x != id);
                }
                app.log("Info", &format!("{} -> {}", t("Anwendung gelöscht", "Application deleted"), name), "Remoteject.Delete");
            }),
        );
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        let en = self.editing;
        let f = &mut self.form;
        // Spalten rechts: Häkchen, Wartezeit 1, Wartezeit 2
        let (chk_w, spin_w, gap) = (170.0, 120.0, ui.spacing().item_spacing.x);
        let right_w = chk_w + 2.0 * spin_w + 2.0 * gap;
        let left_w = (ui.available_width() - right_w - gap).max(200.0);
        let name_w = (left_w * 0.3).clamp(120.0, 200.0);
        let row_h = 42.0;
        // Feste Zelle: Beschriftung oben, Inhalt darunter
        fn cell(ui: &mut egui::Ui, w: f32, h: f32, label: &str, add: impl FnOnce(&mut egui::Ui)) {
            ui.allocate_ui_with_layout(vec2(w, h), Layout::top_down(Align::Min), |ui| {
                ui.set_min_size(vec2(w, h));
                ui.label(if label.is_empty() { " " } else { label });
                add(ui);
            });
        }
        let spin = |ui: &mut egui::Ui, v: &mut i64, enabled: bool| {
            ui.add_enabled(enabled, egui::DragValue::new(v).range(0..=3600).speed(0.2).suffix(" s"));
        };
        // Zeile 1: Name, Parameter, Administrator, Kontextmenü
        ui.horizontal(|ui| {
            cell(ui, name_w, row_h, t("Name", "Name"), |ui| {
                ui.add_enabled(en, egui::TextEdit::singleline(&mut f.name).desired_width(name_w - 4.0));
            });
            cell(ui, left_w - name_w - gap, row_h, t("Parameter", "Parameters"), |ui| {
                ui.add_enabled(en, egui::TextEdit::singleline(&mut f.args).desired_width(f32::INFINITY))
                    .on_hover_text(crate::extapps::PLACEHOLDERS.join("  "));
            });
            cell(ui, chk_w, row_h, "", |ui| {
                ui.add_enabled(en, egui::Checkbox::new(&mut f.run_as_admin, t("Als Administrator starten", "Run as administrator")));
            });
            cell(ui, 2.0 * spin_w + gap, row_h, "", |ui| {
                ui.add_enabled(en, egui::Checkbox::new(&mut f.show_in_context, t("Im Kontextmenü anzeigen", "Show in context menu")));
            });
        });
        // Zeile 2: Pfad, Warten auf Ende
        ui.horizontal(|ui| {
            cell(ui, left_w, row_h, t("Pfad", "Path"), |ui| {
                ui_util::path_picker(ui, &mut f.path, false, en, t("Wählen", "Choose"));
            });
            cell(ui, chk_w, row_h, "", |ui| {
                ui.add_enabled(en, egui::Checkbox::new(&mut f.wait_for_exit, t("Warte auf ende", "Wait for exit")));
            });
            cell(ui, spin_w, row_h, t("Maximale Wartezeit", "Maximum wait time"), |ui| {
                spin(ui, &mut f.max_exit_wait, en && f.wait_for_exit);
            });
        });
        // Zeile 3: Arbeitsverzeichnis, Integrieren
        ui.horizontal(|ui| {
            cell(ui, left_w, row_h, t("Arbeitsverzeichnis", "Working directory"), |ui| {
                ui_util::path_picker(ui, &mut f.working_dir, true, en, t("Wählen", "Choose"));
            });
            cell(ui, chk_w, row_h, "", |ui| {
                ui.add_enabled(en, egui::Checkbox::new(&mut f.integrate, t("Versuche zu integrieren", "Try to integrate")));
            });
            cell(ui, spin_w, row_h, t("Minimale Wartezeit", "Minimum wait time"), |ui| {
                spin(ui, &mut f.min_wait, en && f.integrate);
            });
            cell(ui, spin_w, row_h, t("Maximale Wartezeit", "Maximum wait time"), |ui| {
                spin(ui, &mut f.max_wait, en && f.integrate);
            });
        });
    }
}

impl TabView for ExtAppsTab {
    fn title(&self) -> String {
        t("Externe Anwendungen", "External applications").to_string()
    }
    fn glyph(&self) -> Glyph {
        Glyph::AppWindow
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        let pal = app.pal;
        // Nur Administratoren ändern externe Anwendungen, alle anderen sehen sie nur
        let admin = app.is_admin();
        // Auswahl ungültig geworden (z. B. nach Löschen)?
        if let Some(id) = self.selected {
            if app.app_by_id(id).is_none() && !self.editing {
                self.selected = None;
                self.form = ExtApp::default();
            }
        }
        egui::Panel::bottom("extapps_settings").frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 4, bottom: 0 })).show(ui, |ui| {
            ui_util::group_box(ui, t("Anwendungseinstellungen", "Application settings"), |ui| self.settings_ui(ui));
            ui.add_space(4.0);
            if !admin {
                ui_util::footer_right(ui, ui_util::read_only_hint);
                return;
            }
            ui_util::footer_right(ui, |ui| {
                let ed = self.editing;
                let sel = self.selected.is_some();
                if ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), ed).clicked() {
                    self.editing = false;
                    match self.selected {
                        Some(id) => self.select(app, id),
                        None => self.form = ExtApp::default(),
                    }
                }
                if ui_util::why(ui_util::icon_button(ui, Glyph::Delete, t("Löschen", "Delete"), sel && !ed), if ed { Some(ui_util::while_editing()) } else { (!sel).then(ui_util::pick_first) }).clicked() {
                    self.delete(app);
                }
                if ui_util::why(ui_util::icon_button(ui, Glyph::New, t("Neu", "New"), !ed), ed.then(ui_util::while_editing)).clicked() {
                    self.form = ExtApp::default();
                    self.editing = true;
                }
                if ui_util::why(ui_util::icon_button(ui, Glyph::Edit, t("Bearbeiten", "Edit"), sel && !ed), if ed { Some(ui_util::while_editing()) } else { (!sel).then(ui_util::pick_first) }).clicked() {
                    self.editing = true;
                }
                if ui_util::why(ui_util::icon_button(ui, Glyph::Save, t("Speichern", "Save"), ed), (!ed).then(ui_util::not_editing)).clicked() {
                    self.save(app);
                }
            });
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            ui_util::group_box(ui, t("Anwendungen", "Applications"), |ui| {
                let h = ui.available_height() - 34.0;
                let cols = columns(ui.available_width(), &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]);
                let heads = [
                    t("Name", "Name"),
                    t("Pfad", "Path"),
                    t("Parameter", "Parameters"),
                    t("Als Administrator starten", "Run as administrator"),
                    t("Ausführen in", "Run in"),
                    t("Integrieren", "Integrate"),
                    t("Warten auf beenden", "Wait for exit"),
                    t("Im Kontextmenü anzeigen", "Show in context menu"),
                ];
                let mut clicked: Option<(i64, bool)> = None;
                let editing = self.editing;
                let selected = self.selected;
                egui::Frame::new().fill(pal.grid_bg).stroke(Stroke::new(1.0, pal.grid_line)).show(ui, |ui| {
                    table(ui, "extapps_table", cols, h)
                        .header(22.0, |mut head| {
                            for name in heads {
                                head.col(|ui| {
                                    head_cell(ui, &pal, name, None);
                                });
                            }
                        })
                        .body(|body| {
                            body.rows(22.0, app.apps.len(), |mut row| {
                                let a = &app.apps[row.index()];
                                row.set_selected(selected == Some(a.id));
                                row.col(|ui| text_cell(ui, &a.name));
                                row.col(|ui| text_cell(ui, &a.path));
                                row.col(|ui| text_cell(ui, &a.args));
                                row.col(|ui| check_cell(ui, &pal, a.run_as_admin));
                                row.col(|ui| text_cell(ui, &a.working_dir));
                                row.col(|ui| check_cell(ui, &pal, a.integrate));
                                row.col(|ui| check_cell(ui, &pal, a.wait_for_exit));
                                row.col(|ui| check_cell(ui, &pal, a.show_in_context));
                                let r = row.response();
                                if (r.clicked() || r.double_clicked()) && !editing {
                                    clicked = Some((a.id, r.double_clicked()));
                                }
                            });
                        });
                });
                if let Some((id, edit)) = clicked {
                    self.select(app, id);
                    self.editing = edit && admin;
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_only_once() {
        let (mut app, _g) = crate::app::tests::test_app_with_data_dir();
        let mut tab = ExtAppsTab::new(&app);
        let mut save = |app: &mut App, id: i64, name: &str| {
            tab.form = ExtApp { id, name: name.into(), path: "x.exe".into(), ..Default::default() };
            tab.editing = true;
            tab.save(app);
            !tab.editing
        };
        assert!(save(&mut app, 0, "WinSCP") && save(&mut app, 0, "PuTTY"));
        assert!(!save(&mut app, 0, "winscp"), "gibt es schon");
        let id = app.apps.iter().find(|a| a.name == "PuTTY").unwrap().id;
        assert!(!save(&mut app, id, "WinSCP") && save(&mut app, id, "putty"), "umbenannt");
        assert_eq!(app.apps.len(), 2);
        // Aus der Zeit ohne Prüfung: zwei mit demselben Namen
        app.db.save_app(&ExtApp { name: "WinSCP".into(), path: "y.exe".into(), ..Default::default() }).unwrap();
        app.apps = app.db.load_apps();
        let id = app.apps.iter().find(|a| a.path == "y.exe").unwrap().id;
        assert!(save(&mut app, id, "WinSCP"), "bleibt änderbar");
    }
}
