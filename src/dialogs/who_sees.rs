//! Benutzer und Rollen > Sichtbare Ordner…: was ein Konto im Baum sieht und ändern darf. Das
//! Gegenstück zu "Rechte am Ordner", das je Ordner die Konten zeigt. Nur zum Ansehen.

use crate::app::{App, DialogView};
use crate::dbfile::file::{Account, AccountState, Role};
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::model::*;
use crate::ui_util;
use egui::{vec2, RichText};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    None,
    View,
    Edit,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub depth: usize,
    /// Selbst geschützt (nicht nur in einem geschützten Ordner)
    pub protected: bool,
    pub access: Access,
}

pub struct WhoSeesDlg {
    user: Account,
    pub rows: Vec<Row>,
    /// Nur Ordner, die das Konto nicht sieht
    only_hidden: bool,
}

/// Alle Team-Ordner im Baum des angemeldeten Administrators, mit dem Zugriff von `user`.
pub fn rows(app: &App, user: &Account) -> Vec<Row> {
    let mut out = Vec::new();
    collect(app, user, ROOT_FOLDER, 0, &mut out);
    out
}

fn collect(app: &App, user: &Account, parent: &str, depth: usize, out: &mut Vec<Row>) {
    let (folders, _) = app.children(parent);
    for f in folders.into_iter().filter(|f| !f.deleted && !app.is_personal_root(&f.id)).cloned().collect::<Vec<_>>() {
        out.push(Row { access: access(app, user, &f.id), protected: app.is_protected(&f.id), id: f.id.clone(), name: f.title().to_string(), depth });
        if depth < 64 {
            collect(app, user, &f.id, depth + 1, out);
        }
    }
}

/// Zugriff nach dem nächsten geschützten Ordner (er selbst eingeschlossen), sonst nach der Rolle.
pub fn access(app: &App, user: &Account, folder: &str) -> Access {
    if user.state == AccountState::Blocked {
        return Access::None;
    }
    let scope = app.ancestors(folder).into_iter().find(|f| app.is_protected(&f.id)).map(|f| f.id.clone());
    let edit = match scope {
        None => true,
        Some(s) => match app.db.file().and_then(|o| o.folder_access(&s)).and_then(|a| a.members.into_iter().find(|m| m.0.eq_ignore_ascii_case(&user.id))) {
            None => return Access::None,
            Some((_, edit)) => edit || user.role == Role::Admin,
        },
    };
    if edit && user.role.can_edit() { Access::Edit } else { Access::View }
}

impl WhoSeesDlg {
    pub fn new(app: &App, user: &Account) -> Self {
        WhoSeesDlg { rows: rows(app, user), user: user.clone(), only_hidden: false }
    }
}

impl DialogView for WhoSeesDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let pal = app.pal;
        let title = tf("Sichtbare Ordner von \"{}\"", "Folders visible to \"{}\"", &[&self.user.username]);
        let (mut open, mut close) = (true, false);
        let win = egui::Window::new(&title)
            .id(egui::Id::unique("who_sees"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(520.0)
            .max_width(520.0);
        ui_util::titled(ctx, win, Glyph::Folder, &title, Some(&mut open), |ui| {
            let seen = self.rows.iter().filter(|r| r.access != Access::None).count();
            ui.label(tf("Rolle {}. Sieht {} von {} Ordnern.", "Role {}. Sees {} of {} folders.", &[self.user.role.label(), &seen.to_string(), &self.rows.len().to_string()]));
            if self.user.state != AccountState::Active {
                ui.add(egui::Label::new(RichText::new(match self.user.state {
                    AccountState::Blocked => t("Das Konto ist gesperrt und sieht deshalb nichts.", "The account is blocked and therefore sees nothing."),
                    _ => t("Das Konto ist pausiert: was hier steht, sieht es erst wieder, wenn es aktiv ist.", "The account is paused: it sees what is listed here only once it is active again."),
                }).color(pal.danger)).wrap());
            }
            ui.add_space(4.0);
            ui.checkbox(&mut self.only_hidden, t("Nur Ordner, die das Konto nicht sieht", "Only folders the account does not see"));
            ui.add_space(4.0);
            let shown: Vec<&Row> = self.rows.iter().filter(|r| !self.only_hidden || r.access == Access::None).collect();
            egui::Frame::new().fill(pal.grid_bg).stroke(egui::Stroke::new(1.0, pal.grid_line)).inner_margin(4).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("who_sees_rows").max_height(340.0).min_scrolled_height(340.0).auto_shrink([false, false]).show_rows(ui, 22.0, shown.len(), |ui, range| {
                    for r in &shown[range] {
                        ui.allocate_ui_with_layout(vec2(ui.available_width(), 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add_space(r.depth as f32 * 16.0);
                            let (text, col) = match r.access {
                                Access::Edit => (t("darf ändern", "may edit"), pal.text),
                                Access::View => (t("darf ansehen", "may view"), pal.text),
                                Access::None => (t("kein Zugriff", "no access"), pal.text_weak),
                            };
                            let (g, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
                            icons::paint(ui.painter(), g, Glyph::Folder, pal.dark);
                            ui.add(egui::Label::new(RichText::new(&r.name).color(col)).truncate());
                            if r.protected {
                                let (g, resp) = ui.allocate_exact_size(vec2(11.0, 11.0), egui::Sense::hover());
                                icons::paint(ui.painter(), g, Glyph::Lock, pal.dark);
                                resp.on_hover_text(t("Geschützter Ordner: nur für freigegebene Benutzer sichtbar", "Protected folder: visible only to users it is shared with"));
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.label(RichText::new(text).color(col));
                            });
                        });
                    }
                });
            });
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(t(
                "Persönliche Bereiche stehen nicht hier, die sieht nur ihr Besitzer. Ändern: Rechtsklick auf den Ordner > \"Rechte am Ordner\".",
                "Personal areas are not listed, only their owner sees them. To change it: right-click the folder > \"Folder permissions\".",
            )).color(pal.text_weak)).wrap());
            ui.add_space(8.0);
            ui.separator();
            ui_util::footer_row(ui, |ui| {
                close = ui_util::icon_button(ui, Glyph::Exit, t("Schließen", "Close"), true).clicked();
            });
        });
        open && !close
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Der geschützte Ordner der Demo: `bearbeiter` darf darin nur lesen, `leser` sieht ihn nicht, ein
    /// gesperrtes Konto sieht nichts. Das eigene Bild des Kontos muss dazu passen.
    #[test]
    fn matches_what_the_account_sees() {
        let (_g, app) = crate::testutil::demo_app("who-sees", None);
        let rz = crate::testutil::demo_protected(&app).unwrap();
        let users = app.db.file().unwrap().users();
        let user = |n: &str| users.iter().find(|u| u.username == n).unwrap().clone();
        let at = |n: &str| rows(&app, &user(n)).into_iter().find(|r| r.id == rz.id).unwrap();
        assert_eq!((at("admin").access, at("bearbeiter").access, at("leser").access), (Access::Edit, Access::View, Access::None));
        assert!(at("leser").protected);
        assert_eq!(access(&app, &user("leser"), ROOT_FOLDER), Access::View, "ohne Schutz sehen alle, Leser nur lesend");
        let blocked = Account { state: AccountState::Blocked, ..user("admin") };
        assert!(rows(&app, &blocked).iter().all(|r| r.access == Access::None));
        let mine = app.personal.clone().expect("persönlicher Bereich");
        assert!(!rows(&app, &user("admin")).iter().any(|r| same_id(&r.id, &mine)));
    }
}
