//! Rechte am Ordner: schützen, Mitglieder und "darf ändern". Nur Administratoren, nur Ordner der Ebenen 1 bis 3.

use crate::app::{App, DialogView};
use crate::dbfile::file::Role;
use crate::dbfile::rings::MAX_PROTECT_DEPTH;
use crate::i18n::{t, tf};
use crate::model::*;
use egui::{vec2, Color32, RichText};

/// Lässt sich für diesen Ordner der Dialog öffnen? Angemeldet als Administrator (nicht offline),
/// Ordner sichtbar, nicht im Papierkorb, Ebene 1 bis 3, nicht in einem persönlichen Bereich (dort
/// gibt es keine Freigaben, auch nicht im eigenen).
pub fn may_open(app: &App, folder_id: &str) -> bool {
    app.is_admin()
        && app.folder(folder_id).is_some_and(|f| !f.deleted)
        && app.db.file().is_some_and(|f| (1..=MAX_PROTECT_DEPTH).contains(&f.depth_of(folder_id)) && f.owner_of(folder_id).is_none())
}

/// Kontextmenü eines Ordners > Rechte am Ordner…
pub fn open(app: &mut App, folder_id: &str) {
    if may_open(app, folder_id) {
        let d = AccessDlg::new(app, folder_id);
        app.open_dialog(Box::new(d));
    }
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=access`): der erste geschützte Ordner der Demo, sonst der erste
/// Ordner der obersten Ebene.
pub fn demo(app: &mut App) {
    let top = |f: &&Folder| !f.deleted && same_id(&f.parent, ROOT_FOLDER) && !same_id(&f.id, ROOT_FOLDER);
    let id = app.folders.iter().filter(top).find(|f| app.is_protected(&f.id) && !app.in_personal(&f.id)).or_else(|| app.folders.iter().find(top)).map(|f| f.id.clone());
    if let Some(id) = id {
        open(app, &id);
    }
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=accessnew`): erstes Schützen mit Vorschau. Legt in der Demo den
/// Ordner "Kunden" an, mit einer Verbindung auf nur dort benutzte Gruppenanmeldedaten und einer
/// auf die der ersten Verbindung (auch außerhalb benutzt), und öffnet den Dialog auf "Nur
/// ausgewählte Benutzer".
pub fn demo_new(app: &mut App) {
    if !app.is_admin() {
        return;
    }
    let kunden = Folder::new(ROOT_FOLDER, t("Kunden", "Customers"));
    app.save_folder(kunden.clone());
    let mut only = Credential::new(Protocol::Rdp, true);
    only.name = t("Nur Kunden", "Customers only").into();
    app.save_cred(only.clone());
    let shared = app.conns.iter().find(|c| !c.deleted).and_then(|c| c.credential.clone());
    for (name, cred) in [("K-01", Some(only.id.clone())), ("K-02", shared)] {
        let mut c = Connection::new(&kunden.id, Protocol::Rdp);
        c.name = name.into();
        c.credential = cred;
        app.save_conn(c);
    }
    let mut d = AccessDlg::new(app, &kunden.id);
    d.restricted = true;
    app.open_dialog(Box::new(d));
}

/// Eine Zeile der Tabelle: ein aktives oder pausiertes Konto.
#[derive(Clone, Debug)]
pub struct AccessRow {
    pub id: String,
    pub username: String,
    pub display: String,
    pub role: Role,
    /// Box-Schlüssel signiert: Ringe lassen sich an das Konto verpacken
    pub box_ok: bool,
    pub has: bool,
    pub edit: bool,
}

pub struct AccessDlg {
    pub folder_id: String,
    pub name: String,
    /// Nächster geschützter Ordner darüber (Name): zur Wahl stehen nur seine Mitglieder
    pub outer: Option<String>,
    pub restricted: bool,
    pub was_restricted: bool,
    pub rows: Vec<AccessRow>,
    /// Beim ersten Schützen: Gruppeneinträge, die in den Ordner wandern, und solche, die für alle
    /// lesbar bleiben (Namen)
    pub moved: Vec<String>,
    pub shared: Vec<String>,
    pub error: Option<String>,
    /// Konto-ID des Superadmin bei gültigem Eintrag: seine Zeile ist gesperrt, er bleibt Mitglied
    pub superadmin: Option<String>,
    /// Schutz und Mitglieder, wie sie der Dialog beim Öffnen vorfand
    seen: Option<crate::dbfile::rings::FolderAccess>,
}

impl AccessDlg {
    pub fn new(app: &App, folder_id: &str) -> Self {
        let folder = app.folder(folder_id);
        let name = folder.map(|f| f.title().to_string()).unwrap_or_default();
        let parent = folder.map(|f| f.parent.clone()).unwrap_or_default();
        let ops = app.db.file();
        let outer = app.ancestors(&parent).into_iter().find(|f| app.is_protected(&f.id)).map(|f| (f.id.clone(), f.name.clone()));
        let access = ops.and_then(|o| o.folder_access(folder_id));
        let seen = access.clone();
        let restricted = access.as_ref().is_some_and(|a| a.restricted);
        let members = access.map(|a| a.members).unwrap_or_default();
        let outer_members: Option<Vec<String>> = outer.as_ref().map(|(id, _)| ops.and_then(|o| o.folder_access(id)).map(|a| a.members.into_iter().map(|m| m.0).collect()).unwrap_or_default());
        let rows = ops
            .map(|o| o.users())
            .unwrap_or_default()
            .into_iter()
            .filter(|u| u.state != crate::dbfile::file::AccountState::Blocked)
            .filter(|u| u.role == Role::Admin || outer_members.as_ref().is_none_or(|m| m.iter().any(|x| x.eq_ignore_ascii_case(&u.id))))
            .map(|u| {
                let admin = u.role == Role::Admin;
                let m = members.iter().find(|(id, _)| id.eq_ignore_ascii_case(&u.id));
                AccessRow {
                    has: admin || m.is_some(),
                    // Neue Mitglieder: Bearbeiter dürfen ändern, bis man es abwählt
                    edit: admin || m.map(|x| x.1).unwrap_or(u.role == Role::Editor),
                    id: u.id,
                    username: u.username,
                    display: u.display_name,
                    role: u.role,
                    box_ok: u.box_ok,
                }
            })
            .collect();
        let (mut moved, mut shared) = (Vec::new(), Vec::new());
        if !restricted {
            if let Some(o) = ops {
                let p = o.protect_preview(folder_id);
                let entry = |id: &String| app.cred(id).map(|c| c.name.clone()).or_else(|| app.profile(id).map(|p| p.name.clone())).unwrap_or_else(|| id.clone());
                moved = p.moved.iter().map(entry).collect();
                shared = p.shared.iter().map(entry).collect();
            }
        }
        // Einmal beim Öffnen: die Gültigkeit kostet eine Signaturprüfung
        let superadmin = ops.and_then(|o| o.superadmin_info()).filter(|i| i.valid).map(|i| i.id);
        AccessDlg { folder_id: folder_id.to_string(), name, outer: outer.map(|o| o.1), restricted, was_restricted: restricted, rows, moved, shared, error: None, superadmin, seen }
    }

    fn is_superadmin(&self, row: &AccessRow) -> bool {
        self.superadmin.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&row.id))
    }

    /// Warum der Haken bei Zugriff gesperrt ist (`None`: frei wählbar): beim Superadmin, dem
    /// Notfallkonto der Firma, und bei den übrigen Administratoren.
    pub fn lock_hint(&self, row: &AccessRow) -> Option<String> {
        if self.is_superadmin(row) {
            Some(crate::dbfile::superadmin::superadmin_in_folders())
        } else if row.role == Role::Admin {
            Some(t("Administratoren haben immer Zugriff.", "Administrators always have access.").into())
        } else {
            None
        }
    }

    /// Mitglieder, wie sie gespeichert werden: angehakte Konten, "darf ändern" nur für Bearbeiter
    /// (Administratoren setzt der Speicher selbst).
    pub fn members(&self) -> Vec<(String, bool)> {
        self.rows.iter().filter(|r| r.has || r.role == Role::Admin || self.is_superadmin(r)).map(|r| (r.id.clone(), r.role == Role::Admin || (r.edit && r.role == Role::Editor))).collect()
    }

    /// "Speichern": schützt, ändert die Freigaben oder gibt frei. Gelingt es, lädt die Ansicht neu
    /// (`true`, der Dialog geht zu); ein Fehler bleibt im Dialog stehen.
    pub fn save(&mut self, app: &mut App) -> bool {
        let res = match app.db.file() {
            Some(o) if app.is_admin() => o.set_folder_access_from(&self.seen, &self.folder_id, self.restricted, self.members()),
            Some(_) => Err(t("Rechte am Ordner ändern nur Administratoren.", "Only administrators change folder permissions.").into()),
            None => Err(t("Keine Datenbank geöffnet.", "No database open.").into()),
        };
        match res {
            Ok(()) => {
                app.reload_all();
                let msg = if self.restricted {
                    tf("Ordner \"{}\" ist jetzt geschützt.", "Folder \"{}\" is protected now.", &[&self.name])
                } else {
                    tf("Ordner \"{}\" ist für alle sichtbar.", "Folder \"{}\" is visible to everyone.", &[&self.name])
                };
                app.log("Info", &msg, "Remoteject.FolderAccess");
                true
            }
            Err(e) => {
                // Ein anderer war schneller: seinen Stand zeigen, darauf baut der nächste Versuch auf
                if e.kind == crate::fault::Kind::Changed {
                    *self = AccessDlg::new(app, &self.folder_id);
                }
                self.error = Some(e.text);
                false
            }
        }
    }
}

/// Hinweiszeile in schwacher Schrift, umbrochen.
fn note(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
}

impl DialogView for AccessDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if !app.is_admin() {
            return false;
        }
        let pal = app.pal;
        let title = tf("Rechte an \"{}\"", "Permissions on \"{}\"", &[&self.name]);
        let mut open = true;
        let (mut save, mut cancel) = (false, false);
        let win = egui::Window::new(&title)
            .id(egui::Id::unique("access-dlg"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(620.0)
            .max_width(620.0);
        crate::ui_util::titled(ctx, win, crate::icons::Glyph::Lock, &title, Some(&mut open), |ui| {
            note(ui, t("Gilt für den Ordner und alles darunter.", "Applies to the folder and everything below it."), pal.text_weak);
            if let Some(o) = &self.outer {
                ui.add_space(4.0);
                note(
                    ui,
                    &tf(
                        "Liegt im geschützten Ordner \"{}\": zur Wahl stehen nur dessen Mitglieder.",
                        "Lies in the protected folder \"{}\": only its members can be chosen.",
                        &[o],
                    ),
                    pal.text_weak,
                );
            }
            ui.add_space(6.0);
            ui.radio_value(&mut self.restricted, false, t("Alle sehen diesen Ordner", "Everyone sees this folder"));
            ui.radio_value(&mut self.restricted, true, t("Nur ausgewählte Benutzer", "Selected users only"));
            if self.restricted {
                ui.add_space(6.0);
                egui::Frame::new().fill(pal.grid_bg).stroke(egui::Stroke::new(1.0, pal.grid_line)).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().id_salt("access-rows").max_height(220.0).show(ui, |ui| {
                        egui::Grid::new("access-grid").num_columns(4).striped(true).spacing(vec2(16.0, 6.0)).show(ui, |ui| {
                            for h in [t("Zugriff", "Access"), t("Benutzer", "User"), t("Rolle", "Role"), t("Darf ändern", "May edit")] {
                                ui.label(RichText::new(h).color(pal.text_weak));
                            }
                            ui.end_row();
                            for i in 0..self.rows.len() {
                                let lock = self.lock_hint(&self.rows[i]);
                                let row = &mut self.rows[i];
                                let admin = row.role == Role::Admin;
                                if lock.is_some() {
                                    row.has = true;
                                }
                                if admin {
                                    row.edit = true;
                                }
                                let r = ui.add_enabled(lock.is_none(), egui::Checkbox::without_text(&mut row.has));
                                if let Some(why) = &lock {
                                    r.on_disabled_hover_text(why.as_str());
                                }
                                ui.horizontal(|ui| {
                                    ui.label(format!("{} ({})", row.display, row.username));
                                    if !row.box_ok {
                                        ui.label(RichText::new(t("muss sich erst anmelden", "must sign in first")).color(pal.text_weak)).on_hover_text(t(
                                            "Das Konto hat sich noch nie mit dieser Version angemeldet. Erst danach lässt sich der Ordner für es freigeben.",
                                            "The account has not signed in with this version yet. Only then can the folder be shared with it.",
                                        ));
                                    }
                                });
                                ui.label(RichText::new(row.role.label()).color(pal.text_weak));
                                let editor = row.role == Role::Editor;
                                let why = if admin {
                                    t("Administratoren dürfen immer ändern.", "Administrators may always edit.")
                                } else if !editor {
                                    t("Die Rolle Leser darf nirgends ändern.", "The reader role may not edit anywhere.")
                                } else {
                                    t("Erst den Zugriff anhaken.", "Tick the access first.")
                                };
                                let mut shown = if editor || admin { row.edit } else { false };
                                let r = ui.add_enabled(editor && row.has, egui::Checkbox::without_text(&mut shown)).on_disabled_hover_text(why);
                                if r.changed() {
                                    row.edit = shown;
                                }
                                ui.end_row();
                            }
                        });
                    });
                });
                ui.add_space(6.0);
                note(
                    ui,
                    t(
                        "Der Inhalt bekommt einen eigenen Schlüssel, den nur die Ausgewählten erhalten. Wer keinen Zugriff hat, sieht den Ordner nicht. Wird jemandem der Zugriff entzogen, wird der Schlüssel erneuert.",
                        "The content gets its own key that only the selected users receive. Whoever has no access does not see the folder. When access is withdrawn, the key is renewed.",
                    ),
                    pal.text,
                );
                if !self.was_restricted {
                    if !self.moved.is_empty() {
                        ui.add_space(4.0);
                        note(ui, &format!("{} {}", t("Wandern in den Ordner:", "Move into the folder:"), self.moved.join(", ")), pal.text);
                    }
                    if !self.shared.is_empty() {
                        ui.add_space(4.0);
                        note(
                            ui,
                            &format!("{} {}", t("Bleiben für alle lesbar, weil auch außerhalb benutzt:", "Stay readable for everyone because they are also used outside:"), self.shared.join(", ")),
                            pal.text,
                        );
                    }
                }
            } else if self.was_restricted {
                ui.add_space(6.0);
                note(
                    ui,
                    t(
                        "Der Ordner wird wieder für alle sichtbar und mit dem gemeinsamen Schlüssel verschlüsselt.",
                        "The folder becomes visible to everyone again and is encrypted with the common key.",
                    ),
                    pal.text,
                );
            }
            if let Some(e) = &self.error {
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(e.as_str()).color(pal.danger)).wrap());
            }
            ui.add_space(8.0);
            ui.separator();
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (s, c) = crate::ui_util::main_and_cancel(ui, t("Speichern", "Save"), true, t("Abbrechen", "Cancel"));
                if c.clicked() {
                    cancel = true;
                }
                if s.clicked() {
                    save = true;
                }
            });
        });
        if save && self.save(app) {
            return false;
        }
        if cancel {
            return false;
        }
        open
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}
