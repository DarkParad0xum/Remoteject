//! Übersicht (Anzeigen > Übersicht): je offener Verbindung ein Rahmen mit Vorschaubild und
//! Status, Klick aktiviert den Tab. Darunter alle Verbindungen mit Erreichbarkeit (Ping).

use super::logbook::{columns, head_cell, icon_cell, table, text_cell};
use crate::app::{App, Tab, TabView};
use crate::i18n::{t, tf, tk};
use crate::icons::{self, Glyph};
use crate::model::Protocol;
use crate::session::SessState;
use crate::ui_util::{self, Mark};
use egui::{vec2, Align, Color32, Layout, Rect, Sense, Stroke};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const THUMB: f32 = 200.0;
const REFRESH: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct OverviewTab {
    thumbs: HashMap<u64, egui::TextureHandle>,
    last: Option<Instant>,
    selected: Option<String>,
}

impl OverviewTab {
    /// Vorschaubilder neu aufnehmen (verkleinert auf höchstens 200x200).
    fn refresh_thumbs(&mut self, app: &App, ids: &[u64]) {
        self.thumbs.retain(|id, _| ids.contains(id));
        for id in ids {
            let Some((w, h, px)) = app.sessions.capture(*id) else { continue };
            let Some(img) = image::RgbaImage::from_raw(w, h, px) else { continue };
            let scale = (THUMB / w.max(1) as f32).min(THUMB / h.max(1) as f32).min(1.0);
            let (tw, th) = (((w as f32 * scale) as u32).max(1), ((h as f32 * scale) as u32).max(1));
            let small = image::imageops::thumbnail(&img, tw, th);
            let ci = egui::ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], small.as_raw());
            match self.thumbs.get_mut(id) {
                Some(tex) => tex.set(ci, egui::TextureOptions::LINEAR),
                None => {
                    let tex = app.ctx.load_texture(format!("overview-thumb-{id}"), ci, egui::TextureOptions::LINEAR);
                    self.thumbs.insert(*id, tex);
                }
            }
        }
        self.last = Some(Instant::now());
    }

    fn sessions_ui(&mut self, ui: &mut egui::Ui, app: &mut App, open: &[(usize, u64)]) {
        let pal = app.pal;
        let dark = app.dark();
        if open.is_empty() {
            start_ui(ui, app);
            return;
        }
        let mut activate: Option<usize> = None;
        egui::ScrollArea::vertical().id_salt("overview_boxes").auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                for (idx, id) in open {
                    let Some(s) = app.sessions.get(*id) else { continue };
                    let mut title: String = s.title.chars().take(30).collect();
                    if s.title.chars().count() > 30 {
                        title.push_str("...");
                    }
                    let (status, mark, col) = match s.state {
                        SessState::Starting => (t("Verbindung wird aufgebaut", "Connecting"), Mark::Half, pal.warn),
                        SessState::Connected => (t("Verbunden", "Connected"), Mark::On, pal.ok),
                        SessState::Closed => (t("Getrennt", "Disconnected"), Mark::Off, pal.text_weak),
                    };
                    let icon = app.conn_icon(&s.spec.conn_id, s.spec.protocol);
                    let tex = self.thumbs.get(id).map(|t| (t.id(), t.resolution_vec2()));
                    let r = ui.allocate_ui_with_layout(vec2(THUMB + 20.0, THUMB + 59.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(THUMB + 20.0);
                        ui_util::group_box(ui, &title, |ui| {
                            let (area, _) = ui.allocate_exact_size(vec2(THUMB, THUMB), Sense::hover());
                            ui.painter().rect_filled(area, 0.0, if dark { Color32::from_rgb(0x10, 0x10, 0x12) } else { Color32::from_rgb(0x2b, 0x2b, 0x2b) });
                            match tex {
                                Some((tid, size)) => {
                                    let r = Rect::from_center_size(area.center(), size);
                                    ui.painter().image(tid, r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                                }
                                None => {
                                    let g = Rect::from_center_size(area.center(), vec2(64.0, 64.0));
                                    icons::paint_icon_id(ui, g, &icon, &app.icon_tex, dark);
                                }
                            }
                            ui.horizontal(|ui| {
                                let (d, _) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
                                ui_util::paint_mark(ui.painter(), d.center(), 4.0, mark, col);
                                ui.label(status);
                            });
                        });
                    });
                    let rect = r.response.rect;
                    let resp = ui.interact(rect, ui.scope_id().with(("ov_box", *id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                    ui_util::name_button(&resp, &format!("{title}, {status}"));
                    if resp.hovered() || resp.has_focus() {
                        ui.painter().rect_stroke(rect.shrink(1.0), 2.0, Stroke::new(1.5, pal.accent), egui::StrokeKind::Inside);
                    }
                    if resp.clicked() {
                        activate = Some(*idx);
                    }
                }
            });
        });
        if let Some(i) = activate {
            app.active_tab = i;
        }
    }

    fn ping_ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        let pal = app.pal;
        let dark = app.dark();
        let pinging = app.ping_rx.is_some() && app.ping_results.len() < app.conns.iter().filter(|c| !c.deleted && c.protocol != Protocol::ExtApp).count();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(t("Erreichbarkeit", "Reachability")).color(pal.label_blue));
            if pinging {
                ui.spinner();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui_util::icon_button_w(ui, Glyph::Search, t("Erreichbarkeit prüfen", "Check reachability"), !pinging, 150.0).clicked() {
                    app.start_ping_all();
                }
                let ok = app.ping_results.values().filter(|v| v.is_some()).count();
                let bad = app.ping_results.values().filter(|v| v.is_none()).count();
                if !app.ping_results.is_empty() {
                    ui.label(egui::RichText::new(tf("{} erreichbar, {} nicht erreichbar", "{} reachable, {} unreachable", &[&ok.to_string(), &bad.to_string()])).color(pal.text_weak));
                }
            });
        });
        let mut conns: Vec<&crate::model::Connection> = app.conns.iter().filter(|c| !c.deleted && c.protocol != Protocol::ExtApp).collect();
        conns.sort_by(|a, b| crate::app::natural_cmp(&a.name, &b.name));
        let cols = columns(ui.available_width(), &[0.8, 1.2, 1.2, 1.0, 0.8]);
        let heads = [t("Status", "Status"), t("Name", "Name"), t("Ziel", "Target"), t("Verbindungsart", "Connection type"), t("Antwortzeit", "Response time")];
        let mut clicked: Option<(String, bool)> = None;
        let selected = self.selected.clone();
        egui::Frame::new().fill(pal.grid_bg).stroke(Stroke::new(1.0, pal.grid_line)).show(ui, |ui| {
            // Der Körper füllt genau den Rest des Panels (keine vorab gerechnete Höhe): ragte er
            // darüber hinaus, wüchse das untere Panel jedes Bild um den Überhang und wanderte nach oben
            table(ui, "overview_ping", cols, 0.0)
                .min_scrolled_height(0.0)
                .max_scroll_height(f32::INFINITY)
                .header(22.0, |mut head| {
                    for name in heads {
                        head.col(|ui| {
                            head_cell(ui, &pal, name, None);
                        });
                    }
                })
                .body(|body| {
                    body.rows(22.0, conns.len(), |mut row| {
                        let c = conns[row.index()];
                        row.set_selected(selected.as_deref() == Some(c.id.as_str()));
                        let res = app.ping_results.get(&c.id);
                        row.col(|ui| {
                            let (mark, col, text) = match res {
                                Some(Some(_)) => (Mark::On, pal.ok, t("Erreichbar", "Reachable")),
                                Some(None) => (Mark::Bad, pal.danger, t("Nicht erreichbar", "Unreachable")),
                                None => (Mark::Off, pal.text_weak, t("Nicht geprüft", "Not checked")),
                            };
                            let (d, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                            ui_util::paint_mark(ui.painter(), d.center(), 4.5, mark, col);
                            text_cell(ui, text);
                        });
                        row.col(|ui| icon_cell(ui, &app.conn_icon(&c.id, c.protocol), &app.icon_tex, dark, &c.name));
                        row.col(|ui| text_cell(ui, &c.target));
                        row.col(|ui| text_cell(ui, tk(c.protocol.label_key())));
                        row.col(|ui| text_cell(ui, &res.and_then(|r| r.map(|ms| format!("{ms} ms"))).unwrap_or_default()));
                        let r = row.response();
                        if r.clicked() || r.double_clicked() {
                            clicked = Some((c.id.clone(), r.double_clicked()));
                        }
                    });
                });
        });
        if let Some((id, dbl)) = clicked {
            if dbl {
                app.connect(&id, None);
            }
            self.selected = Some(id);
        }
    }
}

/// So viele zuletzt benutzte Verbindungen zeigt die leere Übersicht.
const RECENT: usize = 12;

/// Zuletzt benutzte Verbindungen, die neueste zuerst.
fn recent(app: &App) -> Vec<&crate::model::Connection> {
    let mut v: Vec<_> = app.conns.iter().filter(|c| !c.deleted && !app.ancestors(&c.parent).iter().any(|f| f.deleted) && c.last_connection.as_deref().is_some_and(|s| !s.trim().is_empty())).collect();
    v.sort_by(|a, b| b.last_connection.cmp(&a.last_connection));
    v.truncate(RECENT);
    v
}

/// Übersicht ohne offene Verbindung: Favoriten und zuletzt Benutztes, ein Klick verbindet.
fn start_ui(ui: &mut egui::Ui, app: &mut App) {
    let line = |c: &crate::model::Connection, note: String| (c.id.clone(), c.name.clone(), c.target.clone(), app.conn_icon(&c.id, c.protocol), note);
    let favs: Vec<_> = app.favorite_conns().into_iter().map(|c| line(c, c.target.clone())).collect();
    let used: Vec<_> = recent(app).into_iter().map(|c| line(c, super::logbook::fmt_stamp(c.last_connection.as_deref().unwrap_or_default()).chars().take(16).collect())).collect();
    let mut go: Option<String> = None;
    egui::ScrollArea::vertical().id_salt("overview_start").auto_shrink([false, false]).show(ui, |ui| {
        ui.columns(2, |cols| {
            let lists = [
                (t("Favoriten", "Favorites"), &favs, t("Noch keine. Rechtsklick auf eine Verbindung im Baum: \"Zu Favoriten hinzufügen\".", "None yet. Right-click a connection in the tree: \"Add to favorites\".")),
                (t("Zuletzt verwendet", "Recently used"), &used, t("Noch keine Verbindung benutzt.", "No connection used yet.")),
            ];
            for (ui, (title, rows, none)) in cols.iter_mut().zip(lists) {
                ui_util::group_box(ui, title, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if rows.is_empty() {
                        ui.add(egui::Label::new(egui::RichText::new(none).color(app.pal.text_weak)).wrap());
                    }
                    for (id, name, target, icon, note) in rows {
                        if start_row(ui, app, name, icon, note).on_hover_text(tf("Verbinden mit {}", "Connect to {}", &[target])).clicked() {
                            go = Some(id.clone());
                        }
                    }
                });
            }
        });
    });
    if let Some(id) = go {
        app.connect(&id, None);
    }
}

/// Zeile in `start_ui`: Symbol, Name, rechts klein der Zusatz.
fn start_row(ui: &mut egui::Ui, app: &App, name: &str, icon: &str, note: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    if resp.hovered() || resp.has_focus() {
        p.rect_filled(rect, 2.0, app.pal.select_weak);
    }
    icons::paint_icon_id(ui, Rect::from_min_size(rect.min + vec2(4.0, 4.0), vec2(16.0, 16.0)), icon, &app.icon_tex, app.dark());
    let font = egui::TextStyle::Body.resolve(ui.style());
    let y = rect.center().y;
    let full = p.layout_no_wrap(name.to_string(), font.clone(), app.pal.text).size().x;
    p.text(egui::pos2(rect.left() + 26.0, y), egui::Align2::LEFT_CENTER, name, font, app.pal.text);
    let small = egui::TextStyle::Small.resolve(ui.style());
    let g = p.layout_no_wrap(note.to_string(), small, app.pal.text_weak);
    // Der Name geht vor: ohne Platz fällt der Zusatz weg, statt in ihn hineinzulaufen
    if 26.0 + full + 12.0 + g.size().x + 6.0 <= rect.width() {
        p.galley(egui::pos2(rect.right() - 6.0 - g.size().x, y - g.size().y / 2.0), g, app.pal.text_weak);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

impl TabView for OverviewTab {
    fn title(&self) -> String {
        t("Übersicht", "Overview").to_string()
    }
    fn glyph(&self) -> Glyph {
        Glyph::Overview
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        // offene Sitzungstabs (der eigene Tab ist während des Zeichnens ein Platzhalter mit Id 0)
        let open: Vec<(usize, u64)> = app
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(i, tab)| match tab {
                Tab::Session { id } if app.sessions.get(*id).is_some() => Some((i, *id)),
                _ => None,
            })
            .collect();
        let title = if open.is_empty() { t("Keine offenen Verbindungen", "No open connections").to_string() } else { tf("Offene Verbindungen ({})", "Open connections ({})", &[&open.len().to_string()]) };
        if self.last.map(|l| l.elapsed() >= REFRESH).unwrap_or(true) {
            let ids: Vec<u64> = open.iter().map(|(_, id)| *id).collect();
            self.refresh_thumbs(app, &ids);
        }
        ui.ctx().request_repaint_after(REFRESH);
        egui::Panel::bottom("overview_ping_panel")
            .resizable(true)
            .default_size(260.0)
            .min_size(120.0)
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 6, bottom: 0 }))
            .show(ui, |ui| self.ping_ui(ui, app));
        egui::CentralPanel::no_frame().show(ui, |ui| {
            ui.label(egui::RichText::new(title).color(app.pal.label_blue));
            self.sessions_ui(ui, app, &open);
        });
    }
}
