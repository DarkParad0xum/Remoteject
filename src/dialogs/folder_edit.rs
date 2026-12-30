//! Ordner bearbeiten / Neuer Ordner.

use crate::saving::{self, Saving};
use crate::app::{App, DialogView, Node};
use crate::dialogs::conn_edit::CloseGuard;
use crate::dialogs::icon_picker::IconPicker;
use crate::dialogs::proto_ui::{self, ColorDialog, DescEditor};
use crate::i18n::{t, tf, tk};
use crate::icons::Glyph;
use crate::model::*;
use crate::ui_util::{self, caption};
use egui::{vec2, Sense};

/// Foto (REMOTEJECT_DIALOG=folderinherit, `conn_edit::demo_inherit`): Ordner auf dem Reiter
/// Einstellungen, `REMOTEJECT_CONNEDIT_TAB` wählt einen anderen.
pub fn demo_inherit(app: &mut App, folder_id: &str) {
    let Some(f) = app.folder(folder_id).cloned() else { return };
    let mut d = FolderEdit::new(f, false);
    d.tab = std::env::var("REMOTEJECT_CONNEDIT_TAB").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    app.open_dialog(Box::new(d));
}

/// Ordner bearbeiten
pub fn open_edit(app: &mut App, folder_id: &str) {
    let Some(f) = app.folder(folder_id).cloned() else { return };
    app.open_dialog(Box::new(FolderEdit::new(f, false)));
}

/// Foto (REMOTEJECT_DIALOG=color): Ordnerdialog des ersten Ordners mit offenem Farbdialog
pub fn demo_color(app: &mut App) {
    let Some(f) = app.folders.iter().find(|f| !f.deleted && f.id != ROOT_FOLDER).cloned() else { return };
    let mut d = FolderEdit::new(f, false);
    d.color_dlg = Some(ColorDialog::new(&d.key, 0xFF0080FFu32 as i64));
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=icons): Ordnerdialog des ersten Ordners mit offener Iconverwaltung, dort ein
/// farbiger Ordner gewählt
pub fn demo_icons(app: &mut App) {
    let Some(f) = app.folders.iter().find(|f| !f.deleted && f.id != ROOT_FOLDER).cloned() else { return };
    let mut d = FolderEdit::new(f, false);
    d.icon_dlg = Some(IconPicker::new(&d.key, &crate::icons::folder_color_id([0, 0, 64])));
    app.open_dialog(Box::new(d));
}

/// Foto (REMOTEJECT_DIALOG=foldernew): neuer Ordner im persönlichen Bereich.
pub fn demo_new(app: &mut App) {
    let parent = app.personal.clone().unwrap_or_else(|| ROOT_FOLDER.into());
    open_new(app, &parent);
}

/// Neuer Ordner
pub fn open_new(app: &mut App, parent: &str) {
    let parent = if app.folder(parent).is_some() { parent.to_string() } else { ROOT_FOLDER.to_string() };
    let f = Folder::new(&parent, "");
    app.open_dialog(Box::new(FolderEdit::new(f, true)));
}

struct FolderEdit {
    key: String,
    is_new: bool,
    folder: Folder,
    tab: usize,
    desc: DescEditor,
    cred_pick: Option<String>,
    cred_row: Option<usize>,
    set_pick: Option<String>,
    set_row: Option<usize>,
    color_dlg: Option<ColorDialog>,
    icon_dlg: Option<IconPicker>,
    focus: bool,
    /// Stand beim Öffnen, zum Zusammenführen mit einem anderen PC
    base: Folder,
    guard: CloseGuard,
    /// Speichern im Hintergrund
    saving: Saving<String>,
}

enum Act {
    None,
    Save,
    Cancel,
    Warn(String),
    NewCred,
    NewSetting,
}

/// Eintrag einer Gruppenliste: Id, Name samt Bereich, Verbindungsart, im Bereich des Ordners?
type Entry = (String, String, Protocol, bool);

/// Was der Ordner von oben bekommt und weitergibt: Verbindungsart, Name, Pfad des Ordners darüber
type Above = (Protocol, String, String);

/// Der Name des Ordners steht fest: der persönliche Bereich selbst heißt immer so, wie er angelegt
/// wurde (umbenennen lehnt auch der Speicher ab). Ordner darin lassen sich umbenennen.
pub fn name_locked(app: &App, folder_id: &str) -> bool {
    app.is_personal_root(folder_id)
}

impl FolderEdit {
    fn new(mut folder: Folder, is_new: bool) -> Self {
        folder.name = folder.title().to_string();
        let key = format!("folder_edit_{}", folder.id);
        let desc = DescEditor::new(&key, &folder.description, &folder.description_ex);
        let mut d = FolderEdit { key, is_new, base: folder.clone(), guard: CloseGuard::default(), saving: Saving::default(), folder, tab: 0, desc, cred_pick: None, cred_row: None, set_pick: None, set_row: None, color_dlg: None, icon_dlg: None, focus: true };
        d.guard.opened = d.edited();
        d
    }

    /// Der Ordner, wie ihn die Felder gerade zeigen (als JSON)
    fn edited(&self) -> String {
        serde_json::to_string(&(&self.folder, self.desc.plain(), self.desc.markup())).unwrap_or_default()
    }

    /// Nach der Bestätigung.
    fn saved(&mut self, app: &mut App, name: String) {
        if self.is_new {
            let id = self.folder.id.clone();
            if let Some(p) = app.folder_mut(&self.folder.parent) {
                if !p.expanded {
                    p.expanded = true;
                    let pid = p.id.clone();
                    app.db.set_folder_expanded(&pid, true);
                }
            }
            app.selected = Some(Node::Folder(id));
            app.log("Info", &format!("{} -> {}", t("Ordner angelegt", "Folder created"), name), "Remoteject.Folder.Save");
        } else {
            app.log("Info", &format!("{} -> {}", t("Ordner gespeichert", "Folder saved"), name), "Remoteject.Folder.Save");
        }
    }

    fn save_in(&mut self, app: &mut App) -> Result<String, crate::fault::Fault> {
        let mut f = self.folder.clone();
        f.name = f.name.trim().to_string();
        f.extra = proto_ui::clean_extra(&f.extra);
        // Nur angefasst übernehmen: das Lesen und Schreiben der Formatierung allein ist keine Änderung
        if self.desc.changed_from(&f.description, &f.description_ex) {
            f.description = self.desc.plain();
            f.description_ex = self.desc.markup();
        }
        if self.is_new {
            f.sorting = app.folders.iter().filter(|x| same_id(&x.parent, &f.parent)).map(|x| x.sorting).max().unwrap_or(0) + 1;
        } else {
            let theirs = app.folder(&f.id).filter(|x| !x.deleted || self.base.deleted).cloned().ok_or_else(crate::dbfile::merge::gone_text)?;
            f = crate::dbfile::merge::typed(&mut self.base, &f, &theirs, false)?;
        }
        let name = f.name.clone();
        app.save_folder(f);
        Ok(name)
    }
}

/// Auswahl + Hinzufügen/Löschen/Neu + Liste der zugeordneten Gruppeneinträge. Zur Auswahl steht nur,
/// was im Bereich des Ordners liegt; eine ältere Zuordnung von außerhalb steht markiert in der Liste
/// (sie wirkt nicht). `enabled == false` (nur ansehen): Auswahl und Knöpfe aus, die Liste scrollt trotzdem.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn group_list(ui: &mut egui::Ui, app: &App, list: &mut Vec<String>, entries: &[Entry], pick: &mut Option<String>, row: &mut Option<usize>, key: &str, act: &mut Act, new_act: Act, enabled: bool, above: &[Above]) {
    let offer: Vec<&Entry> = entries.iter().filter(|e| e.3).collect();
    if pick.as_ref().map(|p| !offer.iter().any(|e| same_id(&e.0, p))).unwrap_or(true) {
        *pick = offer.first().map(|e| e.0.clone());
    }
    ui.add_enabled_ui(enabled, |ui| proto_ui::row_rtl(ui, |ui| {
        if ui_util::icon_button(ui, Glyph::New, t("Neu", "New"), true).clicked() {
            *act = new_act;
        }
        if ui_util::why(ui_util::icon_button(ui, Glyph::Remove, t("Löschen", "Delete"), row.is_some()), row.is_none().then(ui_util::pick_first)).clicked() {
            if let Some(r) = *row {
                if r < list.len() {
                    list.remove(r);
                }
            }
            *row = None;
        }
        if ui_util::why(ui_util::icon_button(ui, Glyph::Add, t("Hinzufügen", "Add"), pick.is_some()), pick.is_none().then(|| t("Es gibt nichts zum Hinzufügen, \"Neu\" legt etwas an.", "There is nothing to add, \"New\" creates one."))).clicked() {
            if let Some(id) = pick.clone() {
                if !list.iter().any(|x| same_id(x, &id)) {
                    let proto = entries.iter().find(|e| same_id(&e.0, &id)).map(|e| e.2);
                    // Den blockierenden Eintrag nennen: liegt er außerhalb des Bereichs, wirkt er
                    // nicht und steht nur markiert in der Liste, sonst suchte man ihn vergeblich
                    let clash = list.iter().filter_map(|x| entries.iter().find(|e| same_id(&e.0, x))).find(|e| Some(e.2) == proto);
                    if let Some(e) = clash {
                        let mut msg = tf(
                            "Je Verbindungsart kann nur ein Eintrag hinzugefügt werden. Schon zugeordnet: {}",
                            "Only one entry per connection type can be added. Already assigned: {}",
                            &[&e.1],
                        );
                        if !e.3 {
                            msg.push_str(t(
                                "\nEr liegt außerhalb des Bereichs dieses Ordners und wirkt hier nicht. Erst entfernen, dann hinzufügen.",
                                "\nIt lies outside this folder's scope and has no effect here. Remove it first, then add.",
                            ));
                        }
                        *act = Act::Warn(msg);
                    } else {
                        list.push(id);
                    }
                }
            }
        }
        let opts: Vec<(Option<String>, String)> = offer.iter().map(|(id, name, p, _)| (Some(id.clone()), format!("{name} ({})", tk(p.label_key())))).collect();
        let w = (ui.available_width() - 4.0).max(120.0);
        ui_util::combo(ui, (key, "pick"), w, pick, &opts);
    }));
    ui.add_space(2.0);
    // Geerbt wird je Verbindungsart nur, wofür der Ordner selbst nichts Wirksames zugeordnet hat
    let own = |p: Protocol| list.iter().filter_map(|x| entries.iter().find(|e| same_id(&e.0, x))).any(|e| e.2 == p && e.3);
    let above: Vec<&Above> = above.iter().filter(|a| !own(a.0)).collect();
    let parts: &[f32] = if above.is_empty() { &[2.0, 1.0] } else { &[2.0, 1.3, 2.0] };
    let wd = ui_util::col_widths(ui.available_width(), parts);
    let heads: Vec<(&str, f32)> = [t("Name", "Name"), t("Verbindungsart", "Connection type"), t("Geerbt von", "Inherited from")].into_iter().zip(wd.iter().copied()).collect();
    ui_util::grid_header(ui, &app.pal, &heads);
    egui::ScrollArea::vertical().id_salt((key, "list")).auto_shrink([false, false]).show(ui, |ui| {
        if !enabled {
            ui.disable();
        }
        for (i, id) in list.iter().enumerate() {
            let (name, proto) = match entries.iter().find(|e| same_id(&e.0, id)) {
                Some(e) if e.3 => (e.1.clone(), tk(e.2.label_key()).to_string()),
                Some(e) => (format!("{} ({})", e.1, t("außerhalb des Bereichs, wirkt nicht", "outside its scope, no effect")), tk(e.2.label_key()).to_string()),
                None => (format!("({})", t("gelöscht", "deleted")), String::new()),
            };
            let cells: Vec<(String, f32)> = [name, proto, String::new()].into_iter().zip(wd.iter().copied()).collect();
            if ui_util::grid_row(ui, &app.pal, *row == Some(i), &cells, &[]).clicked() {
                *row = Some(i);
            }
        }
        for (p, name, place) in above {
            proto_ui::inherited_row(ui, app, &[(name.clone(), wd[0]), (tk(p.label_key()).to_string(), wd[1]), (place.clone(), wd[2])]);
        }
    });
}

impl DialogView for FolderEdit {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.guard.confirmed() {
            return false;
        }
        // Ohne Recht (Leser, Datenbank nur lesend, im Ordner nur lesen): nur ansehen. Ein neuer
        // Ordner liegt im Bereich seines Elternordners
        let at = if self.is_new { self.folder.parent.clone() } else { self.folder.id.clone() };
        let ro = !app.can_edit_in(&at);
        let busy = self.saving.busy();
        let mut open = true;
        let mut act = Act::None;
        let mut open_color = false;
        let mut open_icon = false;
        let title = t("Ordner", "Folder");
        let key = self.key.clone();
        ui_util::dialog_window(ctx, &key, crate::icons::system_glyph(&self.folder.icon).unwrap_or(Glyph::Folder), title, vec2(620.0, 420.0), &mut open, |ui| {
            let app_ro: &App = app;
            proto_ui::tab_strip(
                ui,
                &mut self.tab,
                &[
                    t("Allgemein", "General"),
                    t("Anmeldedaten", "Credentials"),
                    t("Einstellungen", "Settings"),
                    t("Starte vorher", "Start before"),
                    t("Starte nachher", "Start after"),
                    t("Beschreibung", "Description"),
                    t("Zusatzdaten", "Additional data"),
                ],
            );
            let page_h = (ui.available_height() - 54.0).max(200.0);
            proto_ui::tab_page(ui, |ui| {
                ui.set_min_height(page_h);
                ui.set_max_height(page_h);
                self.saving.lock_fields(ui);
                let parent = app_ro.inherits_above(&self.folder).map(str::to_string);
                let from = parent.as_deref();
                // Gesperrt wird erst innerhalb der Listen, damit sie scrollen
                match self.tab {
                    0 => {
                        caption(ui, t("Name", "Name"));
                        let r = ui_util::text_full(ui, &mut self.folder.name, !ro && !name_locked(app_ro, &self.folder.id));
                        if self.focus {
                            r.request_focus();
                            self.focus = false;
                        }
                        // Die Wurzel und der persönliche Bereich liegen in nichts
                        if self.is_new || !(same_id(&self.folder.id, ROOT_FOLDER) || app_ro.is_personal_root(&self.folder.id)) {
                            proto_ui::place_row(ui, app_ro, &self.folder.parent, self.is_new);
                        }
                    }
                    1 => {
                        let place = |f: &Folder| app_ro.place_path(&f.id).join(" > ");
                        let above: Vec<Above> = Protocol::ALL.into_iter().filter_map(|p| app_ro.inherited_credential_from(from?, p).map(|(f, c)| (p, c.name.clone(), place(f)))).collect();
                        let mut entries: Vec<Entry> = app_ro.creds.iter().filter(|c| c.is_group).map(|c| (c.id.clone(), app_ro.scoped_label(&c.name, &c.scope), c.protocol, app_ro.in_scope(&c.scope, &at))).collect();
                        entries.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| crate::app::natural_cmp(&a.1, &b.1)));
                        group_list(ui, app_ro, &mut self.folder.credentials, &entries, &mut self.cred_pick, &mut self.cred_row, &format!("{key}_cred"), &mut act, Act::NewCred, !ro, &above);
                    }
                    2 => {
                        let place = |f: &Folder| app_ro.place_path(&f.id).join(" > ");
                        let above: Vec<Above> = Protocol::ALL.into_iter().filter_map(|p| app_ro.inherited_settings_from(from?, p).map(|(f, s)| (p, s.name.clone(), place(f)))).collect();
                        let mut entries: Vec<Entry> = app_ro.profiles.iter().filter(|p| p.is_group).map(|p| (p.id.clone(), app_ro.scoped_label(&p.name, &p.scope), p.protocol, app_ro.in_scope(&p.scope, &at))).collect();
                        entries.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| crate::app::natural_cmp(&a.1, &b.1)));
                        group_list(ui, app_ro, &mut self.folder.settings, &entries, &mut self.set_pick, &mut self.set_row, &format!("{key}_set"), &mut act, Act::NewSetting, !ro, &above);
                    }
                    3 => {
                        let h = (ui.available_height() - 60.0).max(80.0);
                        proto_ui::apps_list(ui, app_ro, &mut self.folder.apps_before, &format!("{key}_before"), h, !ro, from, true);
                    }
                    4 => {
                        let h = (ui.available_height() - 60.0).max(80.0);
                        proto_ui::apps_list(ui, app_ro, &mut self.folder.apps_after, &format!("{key}_after"), h, !ro, from, false);
                    }
                    5 => self.desc.ui(ui, !ro),
                    _ => proto_ui::extra_grid(ui, app_ro, &mut self.folder.extra, &format!("{key}_extra"), !ro),
                }
            });
            ui.add_space(4.0);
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
                let still = !self.saving.shown();
                if ui.add_enabled_ui(still, |ui| proto_ui::icon_id_button(ui, app_ro, &self.folder.icon, t("Icon", "Icon"))).inner.clicked() {
                    open_icon = !busy;
                }
                if ui_util::icon_button(ui, Glyph::Palette, t("Farbe", "Color"), still).clicked() {
                    open_color = !busy;
                }
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                ui.painter().rect_filled(r, 2.0, ui_util::color_from_argb(self.folder.color));
                ui.painter().rect_stroke(r, 2.0, egui::Stroke::new(1.0, app_ro.pal.border), egui::StrokeKind::Inside);
                saving::save_note(ui, app_ro, &self.saving);
            });
        });
        if open_color {
            self.color_dlg = Some(ColorDialog::new(&self.key, self.folder.color));
        }
        if open_icon {
            self.icon_dlg = Some(IconPicker::new(&self.key, &self.folder.icon));
        }
        if let Some(d) = &mut self.color_dlg {
            if let Some(r) = d.show(ctx) {
                if let Some(c) = r {
                    self.folder.color = ui_util::argb_from_color(c);
                }
                self.color_dlg = None;
            }
        }
        if let Some(d) = &mut self.icon_dlg {
            if let Some(r) = d.show(ctx, app) {
                if let Some(id) = r {
                    self.folder.icon = id;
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
            Act::Warn(msg) => app.info(title, &msg),
            // Neue Gruppeneinträge beginnen im Bereich dieses Ordners
            Act::NewCred => crate::dialogs::credentials::open_in(app, &at),
            Act::NewSetting => crate::dialogs::settings_groups::open_in(app, &at),
            // "Schließen": nach einem Abbruch der Verbindung stehen hier noch Eingaben
            Act::Cancel if ro => open = false,
            Act::Cancel => return false,
            // Ohne Recht gibt es keinen Knopf dafür; auch sonst nie speichern
            Act::Save if ro => return false,
            Act::Save if self.folder.name.trim().is_empty() => app.error(title, t("Bitte einen Namen angeben.", "Please enter a name.")),
            Act::Save => {
                self.color_dlg = None;
                self.icon_dlg = None;
                let what = self.folder.name.trim().to_string();
                app.begin_saving(&mut self.saving, &what);
            }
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

    #[test]
    fn saves_in_background() {
        let (mut app, mut srv, _g) = crate::saving::tests::online();
        let id = std::cell::RefCell::new(String::new());
        crate::saving::tests::dialog_flow(
            &mut app,
            &mut srv,
            true,
            t("Speichern", "Save"),
            |_| {
                let f = Folder::new(ROOT_FOLDER, "Neuer Ordner");
                *id.borrow_mut() = f.id.clone();
                Box::new(FolderEdit::new(f, true))
            },
            |app| app.folder(&id.borrow()).is_some(),
        );
    }
}
