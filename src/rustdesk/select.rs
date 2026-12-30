//! Rechtsklick auf "RustDesk" > Adressbücher auswählen: welche im Baum stehen. Gilt für das eigene
//! Konto; abgewählte werden nicht abgerufen.

use super::DEVICE_LIST;
use crate::app::{App, DialogView};
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::ui_util;
use egui::{vec2, Align2, RichText};

pub fn open(app: &mut App) {
    if app.rustdesk.books.is_empty() {
        let why = app.rustdesk.error.clone().unwrap_or_else(|| t("Die Adressbücher sind noch nicht geladen.", "The address books are not loaded yet.").into());
        return app.error("RustDesk", &why);
    }
    let items = app.rustdesk.books.iter().map(|b| Item { guid: b.guid.clone(), name: b.name.clone(), on: b.shown }).collect();
    app.open_dialog(Box::new(SelectDlg { items, filter: String::new() }));
}

/// Foto (`REMOTEJECT_DIALOG=rustdeskbooks`)
pub fn demo(app: &mut App) {
    super::demo(app);
    open(app);
}

struct Item {
    guid: String,
    name: String,
    on: bool,
}

struct SelectDlg {
    items: Vec<Item>,
    filter: String,
}

/// Auswahl zum Speichern: alle angehakt heißt "alle", auch künftige.
fn chosen(items: &[Item]) -> Option<Vec<String>> {
    (!items.iter().all(|i| i.on)).then(|| items.iter().filter(|i| i.on).map(|i| i.guid.clone()).collect())
}

impl DialogView for SelectDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let (dark, pal) = (app.dark(), app.pal);
        let title = t("Adressbücher auswählen", "Choose address books");
        let refusal = app.favorite_refusal();
        let (mut open, mut ok, mut cancel) = (true, false, false);
        let win = egui::Window::new(title).id(egui::Id::unique("rustdesk_select")).collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(420.0).max_width(420.0);
        ui_util::titled(ctx, win, Glyph::RustDesk, title, Some(&mut open), |ui| {
            ui.label(RichText::new(t("Nur die angehakten stehen im Verbindungsbaum. Gilt für dein Konto.", "Only the checked ones appear in the connection tree. Applies to your account.")).color(pal.text_weak));
            if let Some(why) = &refusal {
                ui.label(RichText::new(why).color(pal.danger));
            }
            ui.add_space(4.0);
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text(t("Filtern", "Filter")).desired_width(f32::INFINITY));
            ui.add_space(4.0);
            let q = self.filter.trim().to_lowercase();
            let hit = |i: &Item| q.is_empty() || i.name.to_lowercase().contains(&q);
            let stroke = ui.visuals().widgets.noninteractive.bg_stroke.color;
            egui::Frame::new().fill(pal.grid_bg).stroke(egui::Stroke::new(1.0, stroke)).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().max_height(300.0).min_scrolled_height(300.0).auto_shrink([false, false]).show(ui, |ui| {
                    for i in self.items.iter_mut().filter(|i| hit(i)) {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut i.on, "").on_hover_text(&i.name);
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
                            icons::paint(ui.painter(), r, if i.guid == DEVICE_LIST { Glyph::Network } else { Glyph::Folder }, dark);
                            if ui.add(egui::Label::new(i.name.as_str()).truncate().sense(egui::Sense::click())).clicked() {
                                i.on = !i.on;
                            }
                        });
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                // Wirken auf das, was der Filter zeigt
                for (label, on) in [(t("Alle", "All"), true), (t("Keine", "None"), false)] {
                    if ui.button(label).clicked() {
                        self.items.iter_mut().filter(|i| hit(i)).for_each(|i| i.on = on);
                    }
                }
                let n = self.items.iter().filter(|i| i.on).count();
                ui.label(RichText::new(tf("{} von {} ausgewählt", "{} of {} selected", &[&n.to_string(), &self.items.len().to_string()])).color(pal.text_weak));
            });
            if self.items.iter().any(|i| !i.on) {
                ui.label(RichText::new(t("Neue Adressbücher erscheinen dann nicht von selbst, sie sind hier anzuhaken.", "New address books then do not appear by themselves, check them here.")).color(pal.text_weak));
            }
            ui.add_space(6.0);
            ui_util::footer_row(ui, |ui| {
                let (o, c) = ui_util::main_or_why(ui, "OK", refusal.as_deref(), t("Abbrechen", "Cancel"));
                ok = o.clicked();
                cancel = c.clicked();
            });
        });
        if ok {
            if let Some(mut a) = app.prefs.rustdesk.clone() {
                a.only = chosen(&self.items);
                if let Err(e) = app.set_rustdesk(a) {
                    app.error("RustDesk", &e);
                    return true;
                }
            }
            return false;
        }
        open && !cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_means_future_ones_too() {
        let item = |g: &str, on| Item { guid: g.into(), name: g.into(), on };
        assert_eq!(chosen(&[item("a", true), item("b", true)]), None);
        assert_eq!(chosen(&[item("a", true), item("b", false)]), Some(vec!["a".to_string()]));
        assert_eq!(chosen(&[item("a", false)]), Some(vec![]));
    }
}
