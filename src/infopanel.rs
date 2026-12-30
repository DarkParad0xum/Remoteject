//! Infobereich über oder unter dem Verbindungsbaum (Ansicht > Infobereich), so breit wie die
//! Navigation; bei eingeklapptem Baum eine eigene Spalte neben dem Reiter. Er erscheint nur, solange
//! eine Karte darin steht, und liegt im Programmfenster selbst: anders als ein Dialog verdeckt ihn
//! kein eingebettetes Sitzungsfenster, man sieht ihn also neben der Sitzung. Erste Karte: der
//! aktuelle OTP-Code einer Verbindung ("OTP anzeigen").

use crate::app::App;
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use egui::{vec2, Rect, RichText, Sense, Stroke, StrokeKind, Ui};

/// Einstellung (Ansicht > Infobereich, je PC wie die übrigen Ansicht-Einstellungen):
/// "Top" über dem Baum, sonst darunter.
pub const KEY: &str = "InfoPanelPosition";

pub fn on_top(app: &App) -> bool {
    app.cfg_str(KEY) == "Top"
}

/// Eine Karte im Infobereich.
pub enum InfoCard {
    Otp {
        conn_id: String,
        name: String,
        /// Code, der zuletzt kopiert wurde: "Kopiert" steht da, bis ein neuer Code kommt
        copied: Option<String>,
    },
}

impl InfoCard {
    fn same(&self, other: &InfoCard) -> bool {
        match (self, other) {
            (InfoCard::Otp { conn_id: a, .. }, InfoCard::Otp { conn_id: b, .. }) => a == b,
        }
    }
}

/// Karte anzeigen; gibt es sie schon (gleiche Verbindung), bleibt es bei der einen.
pub fn show(app: &mut App, card: InfoCard) {
    if !app.info_cards.iter().any(|c| c.same(&card)) {
        app.info_cards.push(card);
    }
}

/// Höhe, die die Karten unter dem Baum brauchen (0 ohne Karten).
pub fn height(app: &App) -> f32 {
    if app.info_cards.is_empty() {
        0.0
    } else {
        6.0 + app.info_cards.len() as f32 * (CARD_H + 6.0)
    }
}

const CARD_H: f32 = 92.0;

/// Karten zeichnen, untereinander, jede mit Schließen-Knopf.
pub fn draw(app: &mut App, ui: &mut Ui) {
    if app.info_cards.is_empty() {
        return;
    }
    // Restzeit zählt sekundengenau weiter, auch ohne Mausbewegung
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    let pal = app.pal;
    let mut close: Option<usize> = None;
    ui.add_space(6.0);
    let mut cards = std::mem::take(&mut app.info_cards);
    for (i, card) in cards.iter_mut().enumerate() {
        let w = ui.available_width() - 8.0;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), CARD_H + 6.0), Sense::hover());
        let r = Rect::from_min_size(rect.min + vec2(4.0, 0.0), vec2(w, CARD_H));
        ui.painter().rect(r, 3.0, pal.input_bg, Stroke::new(1.0, pal.border), StrokeKind::Inside);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink(6.0)));
        let ui = &mut child;
        ui.spacing_mut().item_spacing.y = 4.0;
        match card {
            InfoCard::Otp { conn_id, name, copied } => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tf("OTP: {}", "OTP: {}", &[name.as_str()])).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (cr, resp) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::click());
                        crate::ui_util::name_button(&resp, t("Karte schließen", "Close card"));
                        let col = if resp.hovered() { pal.danger } else { pal.text_weak };
                        let st = Stroke::new(1.2, col);
                        ui.painter().line_segment([cr.left_top() + vec2(2.0, 2.0), cr.right_bottom() - vec2(2.0, 2.0)], st);
                        ui.painter().line_segment([cr.right_top() + vec2(-2.0, 2.0), cr.left_bottom() + vec2(2.0, -2.0)], st);
                        if resp.on_hover_text(t("Schließen", "Close")).clicked() {
                            close = Some(i);
                        }
                    });
                });
                let now = crate::dialogs::otp_view::secret_of(app, conn_id).and_then(|s| crate::otp::Totp::parse(&s).ok()).map(|tp| {
                    let (code, left) = tp.now();
                    (code, left, tp.period)
                });
                let Some((code, left, period)) = now else {
                    ui.label(t("Kein OTP-Geheimnis mehr hinterlegt.", "No OTP secret stored anymore."));
                    continue;
                };
                if copied.as_deref().is_some_and(|c| c != code) {
                    *copied = None;
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(crate::dialogs::otp_view::grouped(&code)).monospace().size(24.0).strong());
                    let r = crate::ui_util::icon_button_w(ui, Glyph::Copy, "", true, 28.0).on_hover_text(t("In die Zwischenablage kopieren", "Copy to clipboard"));
                    if r.clicked() {
                        ui.ctx().copy_text(code.clone());
                        *copied = Some(code.clone());
                    }
                });
                // Restzeit: Balken läuft leer, in den letzten 5 Sekunden in Warnfarbe
                let frac = left as f32 / period as f32;
                let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 5.0), Sense::hover());
                ui.painter().rect_filled(bar, 2.0, pal.border);
                let fill = if left <= 5 { pal.danger } else { pal.accent };
                ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * frac, bar.height())), 2.0, fill);
                let text = tf("Läuft ab in {} s", "Expires in {} s", &[&left.to_string()]);
                let text = if copied.is_some() { format!("{text}  ·  {}", t("Kopiert", "Copied")) } else { text };
                ui.label(RichText::new(text).weak());
            }
        }
    }
    // Karten, die währenddessen neu dazukamen, bleiben erhalten
    cards.append(&mut app.info_cards);
    if let Some(i) = close {
        cards.remove(i);
    }
    app.info_cards = cards;
}
