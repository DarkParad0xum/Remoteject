//! Bausteine der Dialoge: was in jedem Programm gleich ist, kommt aus Frameject, dazu Pfadauswahl, einfache
//! Tabellen und Farben. Alle Dialoge nutzen diese Helfer, damit sie gleich aussehen.

use crate::icons::Glyph;
use crate::theme::Palette;
use egui::{vec2, Color32, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui};
pub use frameject::dialog::*;
pub use frameject::ui::*;

/// Kleines Label über einem Feld (WinForms-Stil).
pub fn caption(ui: &mut Ui, text: &str) {
    ui.add_space(1.0);
    ui.label(RichText::new(text));
}

pub fn caption_blue(ui: &mut Ui, pal: &Palette, text: &str) {
    ui.add_space(1.0);
    ui.label(RichText::new(text).color(pal.label_blue));
}

/// Textfeld über volle Breite.
pub fn text_full(ui: &mut Ui, value: &mut String, enabled: bool) -> Response {
    ui.add_enabled(enabled, egui::TextEdit::singleline(value).desired_width(f32::INFINITY))
}

pub fn password_full(ui: &mut Ui, value: &mut String, enabled: bool) -> Response {
    password_edit(ui, value, f32::INFINITY, enabled, None)
}

/// Pfad-Feld mit "Wählen"-Schaltfläche (Datei- oder Ordnerauswahl).
pub fn path_picker(ui: &mut Ui, value: &mut String, folder: bool, enabled: bool, button_text: &str) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let w = ui.available_width() - 92.0;
        ui.add_enabled(enabled, egui::TextEdit::singleline(value).desired_width(w.max(60.0)));
        if icon_button(ui, Glyph::Open, button_text, enabled).clicked() {
            let dlg = rfd::FileDialog::new();
            let picked = if folder { dlg.pick_folder() } else { dlg.pick_file() };
            if let Some(p) = picked {
                *value = p.display().to_string();
                changed = true;
            }
        }
    });
    changed
}

/// Grund für Knöpfe, die eine Auswahl in der Liste brauchen.
pub fn pick_first() -> &'static str {
    crate::i18n::t("Erst einen Eintrag in der Liste auswählen.", "Select an entry in the list first.")
}

/// Grund für Knöpfe, die beim Bearbeiten ruhen.
pub fn while_editing() -> &'static str {
    crate::i18n::t("Erst die offene Bearbeitung speichern oder abbrechen.", "Save or cancel the open edit first.")
}

/// Grund für "Speichern", solange nichts bearbeitet wird.
pub fn not_editing() -> &'static str {
    crate::i18n::t("Es wird gerade nichts bearbeitet. \"Neu\" oder \"Bearbeiten\" fängt an.", "Nothing is being edited. \"New\" or \"Edit\" starts it.")
}

/// Fuß eines schreibgeschützt geöffneten Dialogs (die Rolle darf hier nichts ändern oder die
/// Datenbank ist nur lesend offen, `App::can_edit`/`is_admin`): die Felder darüber sind
/// ausgegraut, statt Speichern und Abbrechen gibt es nur "Schließen". `true`: geklickt.
pub fn read_only_footer(ui: &mut Ui) -> bool {
    let mut close = false;
    footer_right(ui, |ui| {
        close = icon_button(ui, Glyph::Exit, crate::i18n::t("Schließen", "Close"), true).clicked();
        read_only_hint(ui);
    });
    close
}

/// Hinweis an Stelle der Bearbeiten-Knöpfe, wenn nur angesehen werden darf.
pub fn read_only_hint(ui: &mut Ui) {
    ui.label(RichText::new(crate::i18n::t("Nur ansehen", "View only")).weak());
}

/// Einfache Tabellen-Kopfzeile im Stil des WinForms-DataGridView.
pub fn grid_header(ui: &mut Ui, pal: &Palette, cols: &[(&str, f32)]) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, pal.grid_header);
    let mut x = rect.left();
    // Zeilenkopf
    ui.painter().rect_stroke(Rect::from_min_size(rect.min, vec2(20.0, 22.0)), 0.0, Stroke::new(1.0, pal.grid_line), StrokeKind::Inside);
    x += 20.0;
    for (name, w) in cols {
        let r = Rect::from_min_size(egui::pos2(x, rect.top()), vec2(*w, 22.0));
        ui.painter().rect_stroke(r, 0.0, Stroke::new(1.0, pal.grid_line), StrokeKind::Inside);
        ui.painter().text(egui::pos2(r.left() + 4.0, r.center().y), egui::Align2::LEFT_CENTER, *name, egui::TextStyle::Body.resolve(ui.style()), pal.text);
        x += w;
    }
}

/// Zeile einer einfachen Tabelle; gibt die Response für Klick/Doppelklick zurück.
pub fn grid_row(ui: &mut Ui, pal: &Palette, selected: bool, cells: &[(String, f32)], checks: &[(usize, bool)]) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
    let line: Vec<&str> = cells.iter().map(|c| c.0.as_str()).filter(|t| !t.is_empty()).collect();
    name_option(&resp, ui.is_enabled(), selected, &line.join(", "));
    let bg = if selected { pal.select_weak } else { pal.grid_bg };
    ui.painter().rect_filled(rect, 0.0, bg);
    let head = Rect::from_min_size(rect.min, vec2(20.0, 22.0));
    ui.painter().rect_filled(head, 0.0, if selected { pal.select } else { pal.grid_header });
    if selected {
        let c = head.center();
        ui.painter().add(egui::Shape::convex_polygon(vec![c + vec2(-2.5, -4.0), c + vec2(3.0, 0.0), c + vec2(-2.5, 4.0)], pal.select_text, Stroke::NONE));
    }
    let mut x = rect.left() + 20.0;
    for (i, (text, w)) in cells.iter().enumerate() {
        let r = Rect::from_min_size(egui::pos2(x, rect.top()), vec2(*w, 22.0));
        ui.painter().line_segment([r.right_top(), r.right_bottom()], Stroke::new(1.0, pal.grid_line));
        if let Some((_, on)) = checks.iter().find(|(c, _)| *c == i) {
            let b = Rect::from_center_size(r.center(), vec2(12.0, 12.0));
            ui.painter().rect(b, 2.0, if *on { pal.accent } else { pal.input_bg }, Stroke::new(1.0, if *on { pal.accent } else { pal.border }), StrokeKind::Inside);
            if *on {
                ui.painter().line_segment([b.left_center() + vec2(2.5, 0.0), b.center_bottom() + vec2(0.0, -3.0)], Stroke::new(1.5, Color32::WHITE));
                ui.painter().line_segment([b.center_bottom() + vec2(0.0, -3.0), b.right_top() + vec2(-2.5, 3.0)], Stroke::new(1.5, Color32::WHITE));
            }
        } else {
            let clip = ui.painter().with_clip_rect(r.shrink(1.0));
            clip.text(egui::pos2(r.left() + 4.0, r.center().y), egui::Align2::LEFT_CENTER, text, egui::TextStyle::Body.resolve(ui.style()), pal.text);
        }
        x += w;
    }
    ui.painter().line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, pal.grid_line));
    resp
}

/// Verteilt die verfügbare Breite anteilig auf Spalten.
pub fn col_widths(total: f32, parts: &[f32]) -> Vec<f32> {
    let sum: f32 = parts.iter().sum();
    let avail = (total - 22.0).max(100.0);
    parts.iter().map(|p| avail * p / sum).collect()
}

/// Ja/Nein-Abfrage als einfacher Zustand (für Dialoge, die eine Bestätigung brauchen).
#[derive(Default, Clone)]
pub struct Confirm {
    pub open: bool,
    pub title: String,
    pub text: String,
}

/// Farbe aus .NET-ARGB-int.
pub fn color_from_argb(v: i64) -> Color32 {
    let u = v as i32 as u32;
    Color32::from_rgb(((u >> 16) & 0xff) as u8, ((u >> 8) & 0xff) as u8, (u & 0xff) as u8)
}

pub fn argb_from_color(c: Color32) -> i64 {
    let u: u32 = 0xff00_0000 | ((c.r() as u32) << 16) | ((c.g() as u32) << 8) | c.b() as u32;
    u as i32 as i64
}

/// Die 48 Grundfarben des Windows-Farbdialogs (Farbwerte als Standard-Palette).
pub const BASIC_COLORS: [[u8; 3]; 48] = [
    [255, 128, 128], [255, 255, 128], [128, 255, 128], [0, 255, 128], [128, 255, 255], [0, 128, 255], [255, 128, 192], [255, 128, 255],
    [255, 0, 0], [255, 255, 0], [128, 255, 0], [0, 255, 64], [0, 255, 255], [0, 128, 192], [128, 128, 192], [255, 0, 255],
    [128, 64, 64], [255, 128, 64], [0, 255, 0], [0, 128, 128], [0, 64, 128], [128, 128, 255], [128, 0, 64], [255, 0, 128],
    [128, 0, 0], [255, 128, 0], [0, 128, 0], [0, 128, 64], [0, 0, 255], [0, 0, 160], [128, 0, 128], [128, 0, 255],
    [64, 0, 0], [128, 64, 0], [0, 64, 0], [0, 64, 64], [0, 0, 128], [0, 0, 64], [64, 0, 64], [64, 0, 128],
    [0, 0, 0], [128, 128, 0], [128, 128, 64], [128, 128, 128], [64, 128, 128], [192, 192, 192], [64, 0, 64], [255, 255, 255],
];

/// Großes Fenster in veränderbarer Größe, die je PC gemerkt wird (`key` in `dbreg::GLOBAL_KEYS`, `Breite:Höhe`).
pub struct SizedWindow<'a> {
    pub id: &'static str,
    pub key: &'static str,
    pub icon: crate::icons::Glyph,
    pub title: &'a str,
    /// Größe des Inhalts ab Werk und mindestens
    pub size: egui::Vec2,
    pub min: egui::Vec2,
}

/// Teilt `body` in Baum und Seite, die Grenze lässt sich ziehen. Gemerkt je PC unter `key`.
pub fn split_kept(ui: &mut Ui, app: &mut crate::app::App, key: &str, body: egui::Rect, standard: f32) -> (egui::Rect, egui::Rect) {
    let mut width = tree_width(app, key);
    let parts = frameject::settings::split(ui, body, standard, &mut width);
    keep_tree_width(app, key, width);
    parts
}

pub fn tree_width(app: &crate::app::App, key: &str) -> frameject::settings::TreeWidth {
    frameject::settings::TreeWidth::saved(app.cfg_str(key).parse().ok())
}

pub fn keep_tree_width(app: &mut crate::app::App, key: &str, width: frameject::settings::TreeWidth) {
    if width.changed && app.screenshot.is_none() {
        app.set_cfg(key, &width.own.map(|w| format!("{w:.0}")).unwrap_or_default());
    }
}

impl SizedWindow<'_> {
    /// `add` bekommt die Größe des Inhalts.
    pub fn show<R>(&self, ctx: &egui::Context, app: &mut crate::app::App, open: &mut bool, add: impl FnOnce(&mut Ui, egui::Vec2, &mut crate::app::App) -> R) -> Option<R> {
        // Gemerkt ist die Größe des Inhalts, das Fenster hat dazu Kopfleiste, Ränder und Rahmen
        let style = ctx.global_style();
        let extra = style.spacing.window_margin.sum() + egui::vec2(0.0, CAPTION_H) + egui::Vec2::splat(2.0 * style.visuals.window_stroke.width);
        let room = ctx.content_rect().size() - extra - egui::vec2(8.0, 8.0);
        let saved = app.cfg_str(self.key);
        let saved = saved.split_once(':').and_then(|(w, h)| Some(egui::vec2(w.parse().ok()?, h.parse().ok()?))).filter(|s| s.is_finite());
        let start = saved.unwrap_or(self.size).max(self.min).min(room);
        let win = egui::Window::new(self.title)
            .id(egui::Id::unique(self.id))
            .resizable(true)
            .default_size(start + extra)
            .default_pos(ctx.content_rect().center() - (start + extra) / 2.0)
            .min_size(self.min.min(room) + extra)
            .max_size(room + extra);
        let (size, out) = titled(ctx, win, self.icon, self.title, Some(open), |ui| {
            let size = ui.available_size();
            (size, add(ui, size, app))
        })?;
        // Erst nach dem Loslassen, und nur was gezogen wurde: ein kleines Hauptfenster ändert die gemerkte Größe nicht
        if (size - start).abs().max_elem() > 1.5 && app.screenshot.is_none() && !ctx.input(|i| i.pointer.any_down()) {
            app.set_cfg(self.key, &format!("{:.0}:{:.0}", size.x, size.y));
        }
        Some(out)
    }
}
