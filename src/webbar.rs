//! Adressleiste über einer Webseite im Tab: Zurück, Vor, Neu laden, die Adresse zum Lesen, Ändern und
//! Kopieren. Ob sie da ist, sagt `WebSettings::address_bar`, im offenen Tab das Kontextmenü des Tabs.

use crate::app::App;
use crate::i18n::t;
#[cfg(windows)]
use crate::{icons::Glyph, ui_util};
#[cfg(windows)]
use egui::{text::CCursor, text::CCursorRange, Align, Layout, Rect, Ui};

#[cfg(windows)]
const HEIGHT: f32 = 30.0;

pub fn show_label() -> &'static str {
    t("Adressleiste anzeigen", "Show address bar")
}

/// Platz, den die Leiste der Sitzung oben wegnimmt, 0 ohne
pub fn height(app: &App, id: u64) -> f32 {
    #[cfg(windows)]
    if app.sessions.get(id).and_then(|s| s.web.as_ref()).is_some_and(|w| w.bar_shown()) {
        return HEIGHT;
    }
    let _ = (app, id);
    0.0
}

#[cfg(windows)]
pub fn show(app: &mut App, ui: &mut Ui, id: u64, area: Rect) {
    let free = app.dialogs.is_empty() && app.new_dialogs.is_empty();
    let pal = app.pal;
    let Some(web) = app.sessions.get_mut(id).and_then(|s| s.web.as_mut()) else { return };
    let (back, forward) = web.history();
    let address = web.address();
    let field = egui::Id::unique(("web_address", id));
    // Die Seite hat die Tasten, das Feld gibt sie ab. Ein Wechsel zu einem anderen Programm zählt nicht:
    // wer dort etwas kopiert, findet das Getippte wieder
    if web.take_got_focus() && ui.memory(|m| m.has_focus(field)) {
        ui.memory_mut(|m| m.surrender_focus(field));
        web.typed = None;
    }
    let mut failed = None;
    let mut to_page = false;
    ui.painter().rect_filled(area, 0.0, pal.toolbar);
    ui.scope_builder(egui::UiBuilder::new().max_rect(area.shrink2(egui::vec2(4.0, 2.0))).layout(Layout::left_to_right(Align::Center)), |ui| {
        if !free {
            ui.disable();
        }
        ui.spacing_mut().item_spacing.x = 2.0;
        let button = |ui: &mut Ui, on: bool, g: Glyph, text: &str| {
            let r = ui.add_enabled_ui(on, |ui| ui_util::tool_button(ui, g, "", false)).inner;
            ui_util::name_button(&r, text);
            r.on_hover_text(text).clicked() && on
        };
        if button(ui, back, Glyph::ArrowLeft, t("Zurück", "Back")) {
            web.go(false);
        }
        if button(ui, forward, Glyph::ArrowRight, t("Vor", "Forward")) {
            web.go(true);
        }
        if button(ui, true, Glyph::Refresh, t("Aktualisieren", "Reload")) {
            web.reload();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if button(ui, true, Glyph::Copy, t("Adresse kopieren", "Copy address")) {
                ui.ctx().copy_text(address.clone());
            }
            let mut text = web.typed.clone().unwrap_or_else(|| address.clone());
            let out = egui::TextEdit::singleline(&mut text).id(field).desired_width(ui.available_width() - 4.0).show(ui);
            let r = &out.response;
            select_on_click(ui, r, out.state.clone(), text.chars().count());
            if r.lost_focus() {
                let (enter, esc) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
                web.typed = None;
                to_page = enter || esc;
                if enter {
                    if let Err(e) = web.open(&text) {
                        // Zum Verbessern stehen lassen
                        web.typed = Some(text);
                        r.request_focus();
                        (failed, to_page) = (Some(e), false);
                    }
                }
            } else {
                // Ohne Fokus, etwa nach einem Tabwechsel mitten im Tippen: wieder die Adresse der Seite. Gefragt wird
                // der Speicher, denn `has_focus` sagt auch nein, solange ein anderes Programm vorn ist
                web.typed = ui.memory(|m| m.has_focus(field)).then_some(text);
            }
        });
    });
    ui.painter().hline(area.x_range(), area.bottom() - 0.5, egui::Stroke::new(1.0, pal.border));
    if to_page {
        app.sessions.request_focus(id);
    }
    if let Some(e) = failed {
        app.set_status("Warning", &e);
    }
}

/// Wie im Browser: der Klick in das Feld wählt die ganze Adresse, außer man zieht gleich eine Auswahl auf.
#[cfg(windows)]
fn select_on_click(ui: &Ui, r: &egui::Response, mut state: egui::text_edit::TextEditState, len: usize) {
    let key = r.id.with("select");
    if r.gained_focus() {
        ui.data_mut(|d| d.insert_temp(key, true));
    }
    if ui.input(|i| i.pointer.any_down()) || !ui.data_mut(|d| d.remove_temp::<bool>(key)).unwrap_or(false) {
        return;
    }
    if state.cursor.char_range().is_none_or(|c| c.is_empty()) {
        state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(len))));
        state.store(ui.ctx(), r.id);
        ui.ctx().request_repaint();
    }
}
