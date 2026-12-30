//! Plugin "Externe Verknüpfungen": Programme als Knöpfe in der Werkzeugleiste.
//! Gespeichert als JSON in der AppSetting `PluginExternalLinks`; Änderungen wirken sofort.

use crate::app::{App, TabView};
use crate::i18n::t;
use crate::icons::Glyph;
use crate::ui_util;
use serde::{Deserialize, Serialize};

pub const KEY_LINKS: &str = "PluginExternalLinks";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct ExtLink {
    pub id: String,
    pub name: String,
    pub path: String,
    pub args: String,
    pub working_dir: String,
    pub position: i64,
}

/// Alle Verknüpfungen, sortiert nach Position.
pub fn load_links(app: &App) -> Vec<ExtLink> {
    let raw = app.cfg_str(KEY_LINKS);
    let mut v: Vec<ExtLink> = if raw.trim().is_empty() { Vec::new() } else { serde_json::from_str(&raw).unwrap_or_default() };
    v.sort_by(|a, b| a.position.cmp(&b.position).then_with(|| crate::app::natural_cmp(&a.name, &b.name)));
    v
}

fn save_links(app: &mut App, links: &[ExtLink]) {
    let s = serde_json::to_string(links).unwrap_or_else(|_| "[]".into());
    app.set_cfg(KEY_LINKS, &s);
}

/// Verknüpfung starten.
pub fn run(app: &mut App, l: &ExtLink) {
    let path = l.path.trim();
    if path.is_empty() {
        return;
    }
    match crate::winutil::shell_execute(path, l.args.trim(), l.working_dir.trim(), false, true) {
        Ok(_) => app.log("Info", &format!("{} -> {}", t("Externe Verknüpfung", "External link"), l.name), "Plugin.ExternalLink"),
        Err(e) => app.error(&l.name, &e),
    }
}

/// Plugins > Externe Verknüpfungen > Konfigurieren
pub fn open_config(app: &mut App) {
    app.open_tab(Box::new(ExtLinkTab::default()));
}

#[derive(Default)]
pub struct ExtLinkTab {
    selected: Option<String>,
    /// Bearbeitete Kopie; `None` = Anzeige
    edit: Option<ExtLink>,
    is_new: bool,
}

impl TabView for ExtLinkTab {
    fn title(&self) -> String {
        t("Externe Verknüpfungen", "External links").to_string()
    }
    fn glyph(&self) -> Glyph {
        Glyph::AppWindow
    }
    fn key(&self) -> String {
        "plugin.extlink.config".into()
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        let pal = app.pal;
        let links = load_links(app);
        if let Some(sel) = &self.selected {
            if !links.iter().any(|l| &l.id == sel) {
                self.selected = None;
            }
        }
        let editing = self.edit.is_some();
        egui::Frame::new().inner_margin(egui::Margin::same(8)).show(ui, |ui| {
            // Knopfleiste
            ui.horizontal(|ui| {
                if ui_util::why(ui_util::icon_button(ui, Glyph::New, t("Neu", "New"), !editing), editing.then(ui_util::while_editing)).clicked() {
                    let pos = links.iter().map(|l| l.position).max().map(|p| p + 1).unwrap_or(0);
                    self.edit = Some(ExtLink { id: crate::model::new_id(), position: pos, ..Default::default() });
                    self.is_new = true;
                }
                let sel = self.selected.as_ref().and_then(|id| links.iter().find(|l| &l.id == id)).cloned();
                if ui_util::why(ui_util::icon_button(ui, Glyph::Edit, t("Bearbeiten", "Edit"), !editing && sel.is_some()), if editing { Some(ui_util::while_editing()) } else { sel.is_none().then(ui_util::pick_first) }).clicked() {
                    self.edit = sel.clone();
                    self.is_new = false;
                }
                if ui_util::why(ui_util::icon_button(ui, Glyph::Delete, t("Löschen", "Delete"), !editing && sel.is_some()), if editing { Some(ui_util::while_editing()) } else { sel.is_none().then(ui_util::pick_first) }).clicked() {
                    if let Some(l) = sel.clone() {
                        app.ask(
                            t("Externe Verknüpfungen", "External links"),
                            &format!("{}\n\n{}", t("Verknüpfung wirklich löschen?", "Really delete this link?"), l.name),
                            Box::new(move |app: &mut App| {
                                let mut all = load_links(app);
                                all.retain(|x| x.id != l.id);
                                save_links(app, &all);
                            }),
                        );
                    }
                }
                ui.separator();
                if ui_util::why(ui_util::icon_button(ui, Glyph::Save, t("Speichern", "Save"), editing), (!editing).then(ui_util::not_editing)).clicked() {
                    if let Some(e) = self.edit.clone() {
                        if e.name.trim().is_empty() || e.path.trim().is_empty() {
                            app.error(t("Externe Verknüpfungen", "External links"), t("Name und Pfad müssen angegeben werden.", "Name and path are required."));
                        } else {
                            let mut all = load_links(app);
                            match all.iter_mut().find(|x| x.id == e.id) {
                                Some(x) => *x = e.clone(),
                                None => all.push(e.clone()),
                            }
                            save_links(app, &all);
                            self.selected = Some(e.id);
                            self.edit = None;
                            self.is_new = false;
                        }
                    }
                }
                if ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), editing).clicked() {
                    self.edit = None;
                    self.is_new = false;
                }
            });
            ui.add_space(6.0);
            let list_h = (ui.available_height() * 0.5).max(140.0);
            let cols = ui_util::col_widths(ui.available_width(), &[1.2, 2.6, 1.4, 1.6, 0.6]);
            ui_util::grid_header(
                ui,
                &pal,
                &[
                    ("Name", cols[0]),
                    (t("Pfad", "Path"), cols[1]),
                    (t("Parameter", "Arguments"), cols[2]),
                    (t("Arbeitsverzeichnis", "Working directory"), cols[3]),
                    ("Position", cols[4]),
                ],
            );
            let mut run_link = None;
            egui::ScrollArea::vertical().id_salt("extlink_rows").max_height(list_h).min_scrolled_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for l in &links {
                    let cells = [
                        (l.name.clone(), cols[0]),
                        (l.path.clone(), cols[1]),
                        (l.args.clone(), cols[2]),
                        (l.working_dir.clone(), cols[3]),
                        (l.position.to_string(), cols[4]),
                    ];
                    let selected = self.selected.as_deref() == Some(l.id.as_str());
                    let r = ui_util::grid_row(ui, &pal, selected, &cells, &[]);
                    if r.clicked() && !editing {
                        self.selected = Some(l.id.clone());
                    }
                    if r.double_clicked() && !editing {
                        self.edit = Some(l.clone());
                        self.is_new = false;
                    }
                    r.context_menu(|ui| {
                        if crate::mainui::mi(ui, Glyph::Connect, t("Starten", "Start")) {
                            run_link = Some(l.clone());
                        }
                    });
                }
            });
            if let Some(l) = run_link {
                run(app, &l);
            }
            ui.add_space(8.0);
            // Bearbeitungsfelder
            let shown = self.edit.clone().or_else(|| self.selected.as_ref().and_then(|id| links.iter().find(|l| &l.id == id)).cloned()).unwrap_or_default();
            let mut e = shown;
            ui_util::group_box(ui, if self.is_new { t("Neue Verknüpfung", "New link") } else { t("Verknüpfung", "Link") }, |ui| {
                ui.set_max_width(620.0);
                ui_util::caption(ui, "Name");
                ui_util::text_full(ui, &mut e.name, editing);
                ui_util::caption(ui, t("Pfad", "Path"));
                ui.horizontal(|ui| {
                    let w = ui.available_width() - 92.0;
                    ui.add_enabled(editing, egui::TextEdit::singleline(&mut e.path).desired_width(w.max(60.0)));
                    if ui_util::icon_button(ui, Glyph::Open, t("Wählen", "Browse"), editing).clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter(t("Programme", "Programs"), &["exe", "bat", "cmd", "ps1", "msc", "lnk"]).add_filter(t("Alle Dateien", "All files"), &["*"]).pick_file() {
                            e.path = p.display().to_string();
                            if e.name.trim().is_empty() {
                                e.name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                            }
                        }
                    }
                });
                ui_util::caption(ui, t("Parameter", "Arguments"));
                ui_util::text_full(ui, &mut e.args, editing);
                ui_util::caption(ui, t("Arbeitsverzeichnis", "Working directory"));
                ui_util::path_picker(ui, &mut e.working_dir, true, editing, t("Wählen", "Browse"));
                ui_util::caption(ui, "Position");
                ui.add_enabled(editing, egui::DragValue::new(&mut e.position).range(0..=999));
            });
            if editing {
                self.edit = Some(e);
            }
            ui.add_space(4.0);
            ui.weak(t("Die Verknüpfungen erscheinen sofort als Knöpfe in der Toolbar.", "Links appear immediately as buttons in the toolbar."));
        });
    }
}
