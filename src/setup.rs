//! Ersteinrichtung beim allerersten Start: der Datenordner, im
//! Benutzerprofil (AppData) oder portabel im Programmordner. Danach zeigt das Hauptfenster den
//! Startbildschirm; eine Datenbank legt erst "Neue Datenbank" an. Wahlweise vorher eine
//! Datensicherung wählen: sie wird dann im gewählten Ordner die erste Datenbank.

use crate::i18n::{t, tf};
use egui::{pos2, vec2, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, Ui};
use std::path::PathBuf;

/// Größe des Assistenten (Client-Bereich).
pub const SIZE: [f32; 2] = [430.0, 320.0];

pub struct Choice {
    pub portable: bool,
    /// Datensicherung, die im neuen Datenordner eingespielt wird
    pub restore: Option<PathBuf>,
}

pub struct Wizard {
    can_portable: bool,
    /// Gewählte Datensicherung, bis der Ordner feststeht
    restore: Option<PathBuf>,
}

impl Wizard {
    pub fn new() -> Self {
        Wizard { can_portable: crate::winutil::can_write_exe_dir(), restore: None }
    }

    pub fn ui(&mut self, ui: &mut Ui) -> Option<Choice> {
        let mut choice = None;
        let bg = Color32::from_rgb(0xf0, 0xf0, 0xf0);
        egui::CentralPanel::default().frame(egui::Frame::new().fill(bg).inner_margin(egui::Margin { left: 20, right: 20, top: 14, bottom: 10 })).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            // Kopf: Info-Raute und Titel
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                info_rhombus(ui.painter(), r);
                ui.add_space(2.0);
                ui.label(egui::RichText::new(t("Einrichtungsassistent", "Setup wizard")).font(FontId::new(19.0, egui::FontFamily::Name("bold".into()))).color(Color32::from_rgb(0x15, 0x42, 0x8b)));
            });
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.add_space(38.0);
                let hint = if self.restore.is_some() { t("Wohin soll die Datensicherung?", "Where should the backup go?") } else { t("Bitte wählen Sie eine Option", "Please choose an option") };
                ui.label(egui::RichText::new(hint).size(11.5));
            });
            ui.add_space(8.0);
            if command_link(ui, t("Installation für diesen Benutzer", "Installation for this user"), t("Daten im Benutzerprofil (AppData)", "Data in the user profile (AppData)"), true) {
                choice = Some(Choice { portable: false, restore: self.restore.clone() });
            }
            ui.add_space(6.0);
            if command_link(ui, t("Portable Installation", "Portable installation"), t("Daten im Programmverzeichnis", "Data in the program folder"), self.can_portable) {
                choice = Some(Choice { portable: true, restore: self.restore.clone() });
            }
            ui.add_space(10.0);
            // Sicherung zuerst wählen, der Ordner darüber schließt die Einrichtung ab
            let note = match &self.restore {
                Some(f) => tf("Gewählt: {}", "Selected: {}", &[&f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()]),
                None => t("Vorhandene Daten wiederherstellen", "Restore existing data").to_string(),
            };
            if command_link(ui, t("Datensicherung einspielen", "Restore backup"), &note, true) {
                if let Some(file) = rfd::FileDialog::new().set_title(t("Datensicherung einspielen", "Restore backup")).add_filter("ZIP", &["zip"]).pick_file() {
                    self.restore = Some(file);
                }
            }
            // Fußzeile mit Trennlinie und Hinweis
            let rest = ui.available_rect_before_wrap();
            let line_y = rest.bottom() - 34.0;
            ui.painter().hline(rest.x_range(), line_y, Stroke::new(1.0, Color32::from_gray(0xa0)));
            ui.painter().hline(rest.x_range(), line_y + 1.0, Stroke::new(1.0, Color32::WHITE));
            let shield = Rect::from_min_size(pos2(rest.left() + 4.0, line_y + 10.0), vec2(16.0, 16.0));
            uac_shield(ui.painter(), shield);
            ui.painter().text(
                pos2(shield.right() + 5.0, shield.center().y),
                Align2::LEFT_CENTER,
                t("Der Portable Modus erfordert Schreibrechte im Programmverzeichnis!", "Portable mode requires write access to the program folder!"),
                FontId::proportional(11.5),
                Color32::BLACK,
            );
        });
        choice
    }
}

/// Befehlsschaltfläche wie in Windows-Assistenten: Pfeil, Titel, darunter die Beschreibung.
/// Ausgegraut grau und ohne Klick.
fn command_link(ui: &mut Ui, title: &str, note: &str, enabled: bool) -> bool {
    let w = 310.0;
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(w + 38.0, 46.0), sense);
    let r = Rect::from_min_size(pos2(rect.left() + 38.0, rect.top()), vec2(w, 46.0));
    let resp = ui.interact(r, resp.id, sense);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, title));
    let p = ui.painter();
    if enabled && (resp.hovered() || resp.has_focus()) {
        p.rect(r, 2.0, Color32::from_rgb(0xf4, 0xf9, 0xfd), Stroke::new(1.0, Color32::from_rgb(0xc5, 0xdc, 0xf0)), StrokeKind::Inside);
    }
    let blue = if enabled { Color32::from_rgb(0x00, 0x66, 0xcc) } else { Color32::from_gray(0x99) };
    let a = pos2(r.left() + 10.0, r.top() + 14.0);
    let st = Stroke::new(1.6, blue);
    p.line_segment([a, a + vec2(13.0, 0.0)], st);
    p.line_segment([a + vec2(13.0, 0.0), a + vec2(8.0, -5.0)], st);
    p.line_segment([a + vec2(13.0, 0.0), a + vec2(8.0, 5.0)], st);
    p.text(pos2(r.left() + 30.0, r.top() + 14.0), Align2::LEFT_CENTER, title, FontId::proportional(16.0), blue);
    p.text(pos2(r.left() + 30.0, r.top() + 33.0), Align2::LEFT_CENTER, note, FontId::proportional(11.5), blue);
    enabled && resp.clicked()
}

/// Blaue Info-Raute (eigenes Symbol).
fn info_rhombus(p: &egui::Painter, r: Rect) {
    let c = r.center();
    let h = r.width() / 2.0 - 1.0;
    let pts = vec![c + vec2(0.0, -h), c + vec2(h, 0.0), c + vec2(0.0, h), c + vec2(-h, 0.0)];
    p.add(egui::Shape::convex_polygon(pts, Color32::from_rgb(0x2e, 0x6d, 0xb4), Stroke::new(1.0, Color32::from_rgb(0x1c, 0x4a, 0x86))));
    p.circle_filled(c, h * 0.55, Color32::WHITE);
    p.circle_filled(c + vec2(0.0, -h * 0.28), 1.6, Color32::from_rgb(0x2e, 0x6d, 0xb4));
    p.rect_filled(Rect::from_center_size(c + vec2(0.0, h * 0.12), vec2(2.6, h * 0.4)), 0.5, Color32::from_rgb(0x2e, 0x6d, 0xb4));
}

/// Schild wie das Windows-Symbol für Administratorrechte (eigene Zeichnung).
fn uac_shield(p: &egui::Painter, r: Rect) {
    let u = r.width() / 16.0;
    let at = |x: f32, y: f32| r.min + vec2(x * u, y * u);
    let outline = vec![at(8.0, 1.0), at(14.0, 3.0), at(13.5, 9.5), at(8.0, 15.0), at(2.5, 9.5), at(2.0, 3.0)];
    p.add(egui::Shape::convex_polygon(outline, Color32::from_rgb(0xf2, 0xc2, 0x1b), Stroke::new(1.0, Color32::from_rgb(0x44, 0x55, 0x77))));
    p.add(egui::Shape::convex_polygon(vec![at(8.0, 1.6), at(13.4, 3.4), at(13.1, 8.0), at(8.0, 8.0)], Color32::from_rgb(0x2b, 0x67, 0xc8), Stroke::NONE));
    p.add(egui::Shape::convex_polygon(vec![at(2.9, 8.0), at(8.0, 8.0), at(8.0, 14.2), at(3.1, 9.4)], Color32::from_rgb(0x2b, 0x67, 0xc8), Stroke::NONE));
}
