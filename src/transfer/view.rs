//! Zeichnen des Dateitransfers: links dieser PC, rechts der Server, unten Warteschlange und
//! Protokoll. Was einen Dialog braucht, geht als [`Action`] an `mainui`, alles andere direkt an die
//! Sitzung.

use super::{drag, ItemState, PaneState, PARENT, Side, TransferTab};
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::model::TransferProto;
use crate::tabs::logbook::{columns, head_cell, table, text_cell};
use crate::theme::Palette;
use crate::ui_util;
use egui::{pos2, vec2, Align, Align2, Color32, FontId, Key, Layout, Modifiers, Rect, RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder};
use transfer_core::files::{self, FileEntry};
use transfer_core::remote::{Direction, LogKind};
use std::collections::BTreeSet;

const ROW: f32 = 21.0;
const BAR: f32 = 28.0;

/// Was die Ansicht nicht selbst erledigt
pub enum Action {
    Delete(Side),
    NewFolder(Side),
    Rename(Side, String),
    Rights,
    Move { side: Side, names: Vec<String>, folder: String },
    Error(String),
    /// Terminal im offenen Ordner des Servers
    Terminal,
    Login,
    Reconnect,
}

/// So viele Fehler zeigt ein Meldungsfenster
const MESSAGES: usize = 5;

pub struct ViewState {
    /// Seite mit den Tasten, `None`: woanders
    pub focus: Option<Side>,
    /// Anteil der linken Seite, Höhe des unteren Bereichs
    split: f32,
    bottom: Option<f32>,
    show_log: bool,
    drag: Option<Side>,
    /// Ordner unter der Maus beim Ziehen
    drop_row: Option<(Side, String)>,
    rects: [Rect; 2],
    /// Zeile, die sichtbar werden soll (Pfeiltasten)
    scroll: Option<(Side, usize)>,
    queue_sel: BTreeSet<u64>,
    /// Zuletzt getippte Buchstaben, springen zum passenden Namen
    typed: (String, f64),
}

impl Default for ViewState {
    fn default() -> Self {
        ViewState {
            focus: None,
            split: 0.5,
            bottom: None,
            show_log: false,
            drag: None,
            drop_row: None,
            rects: [Rect::NOTHING; 2],
            scroll: None,
            queue_sel: BTreeSet::new(),
            typed: (String::new(), 0.0),
        }
    }
}

fn idx(s: Side) -> usize {
    match s {
        Side::Local => 0,
        Side::Remote => 1,
    }
}

fn other(s: Side) -> Side {
    match s {
        Side::Local => Side::Remote,
        Side::Remote => Side::Local,
    }
}

pub fn percent(done: u64, total: u64) -> f32 {
    if total == 0 { 0.0 } else { (done as f64 / total as f64).clamp(0.0, 1.0) as f32 }
}

/// Restzeit, `None` ohne brauchbare Geschwindigkeit
fn remaining(done: u64, total: u64, speed: f64) -> Option<String> {
    (speed > 1.0 && total > done).then(|| files::duration(((total - done) as f64 / speed) as u64))
}

/// Neue Auswahl nach einem Klick auf Zeile `i`
fn click(p: &mut PaneState, i: usize, m: Modifiers) {
    let Some(name) = p.entries.get(i).map(|e| e.name.clone()) else { return };
    let anchor = p.cursor.as_ref().and_then(|c| p.entries.iter().position(|e| e.name == *c));
    if m.shift {
        let a = anchor.unwrap_or(i);
        if !m.ctrl {
            p.selected.clear();
        }
        let range: Vec<String> = p.entries[a.min(i)..=a.max(i)].iter().filter(|e| p.shows(e)).map(|e| e.name.clone()).collect();
        p.selected.extend(range);
        // Der Anfang bleibt stehen, damit ein zweites Umschalt+Klick von dort zählt
        if anchor.is_none() {
            p.cursor = Some(name);
        }
        return;
    }
    if m.ctrl {
        if !p.selected.remove(&name) {
            p.selected.insert(name.clone());
        }
    } else {
        p.selected = BTreeSet::from([name.clone()]);
    }
    p.cursor = Some(name);
}

/// Pfeiltasten: Cursor um `by` Zeilen weiter, `up`: ganz oben steht "Übergeordnetes Verzeichnis".
/// Zurück kommt die Zeile, die sichtbar werden soll.
fn step(p: &mut PaneState, up: bool, by: isize, shift: bool) -> Option<usize> {
    let rows: Vec<usize> = (0..p.entries.len()).filter(|i| p.shows(&p.entries[*i])).collect();
    let first = usize::from(up);
    let last = (rows.len() + first).checked_sub(1)?;
    let at = match p.cursor.as_deref() {
        Some(PARENT) if up => Some(0),
        c => c.and_then(|c| rows.iter().position(|i| p.entries[*i].name == c)).map(|r| r + first),
    };
    let to = at.map_or(first.min(last), |a| (a as isize).saturating_add(by).clamp(0, last as isize) as usize);
    let Some(i) = to.checked_sub(first).map(|r| rows[r]) else {
        // Die Zeile gehört zu keiner Auswahl, eine angefangene bleibt mit Umschalt stehen
        if !shift {
            p.selected.clear();
            p.cursor = Some(PARENT.into());
        }
        return Some(0);
    };
    if shift {
        let n = p.entries[i].name.clone();
        p.selected.insert(n.clone());
        p.cursor = Some(n);
    } else {
        click(p, i, Modifiers::NONE);
    }
    Some(to)
}

impl TransferTab {
    /// `free`: kein Dialog offen, `keys`: dazu gehören die Tasten der Ansicht, nicht dem Baum
    pub fn show(&mut self, ui: &mut Ui, r: Rect, pal: &Palette, free: bool, keys: bool, window: isize) -> Vec<Action> {
        // Entf im Editor löscht keine Dateien
        let keys = keys && !self.editor_has_keys();
        let mut out = Vec::new();
        self.poll_local();
        ui.painter().rect_filled(r, 0.0, pal.bg);
        let mut v = std::mem::take(&mut self.view);
        if let Some(p) = ui.input(|i| i.pointer.press_origin().filter(|_| i.pointer.any_pressed())) {
            let on_popup = ui.ctx().layer_id_at(p).is_some_and(|l| l != ui.layer_id());
            if !on_popup {
                v.focus = if v.rects[0].contains(p) {
                    Some(Side::Local)
                } else if v.rects[1].contains(p) {
                    Some(Side::Remote)
                } else {
                    None
                };
            }
        }
        // Balken oben: getrennt oder im Aufbau
        let mut top = r.top();
        if !self.connected() {
            let bar = Rect::from_min_max(r.min, pos2(r.right(), top + 34.0));
            self.status_bar(ui, bar, pal, &mut out);
            top = bar.bottom();
        }
        let bottom = v.bottom.unwrap_or(r.height() * 0.28).clamp(70.0, (r.height() - 160.0).max(70.0));
        let mid = (r.bottom() - bottom).round();
        let x = (r.left() + r.width() * v.split).clamp(r.left() + 120.0, (r.right() - 120.0).max(r.left() + 120.0)).round();
        let left = Rect::from_min_max(pos2(r.left(), top), pos2(x - 2.0, mid - 2.0));
        let right = Rect::from_min_max(pos2(x + 2.0, top), pos2(r.right(), mid - 2.0));
        let vs = ui.interact(Rect::from_min_max(pos2(x - 3.0, top), pos2(x + 3.0, mid - 2.0)), ui.scope_id().with("transfer_split"), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        if vs.dragged() {
            v.split = ((x + vs.drag_delta().x - r.left()) / r.width()).clamp(0.15, 0.85);
        }
        let hs = ui.interact(Rect::from_min_max(pos2(r.left(), mid - 3.0), pos2(r.right(), mid + 3.0)), ui.scope_id().with("transfer_bottom"), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeVertical);
        if hs.dragged() {
            v.bottom = Some(bottom - hs.drag_delta().y);
        }
        v.drop_row = None;
        for (side, rect) in [(Side::Local, left), (Side::Remote, right)] {
            v.rects[idx(side)] = rect;
            let active = keys && v.focus == Some(side);
            ui.push_id(("transfer_pane", idx(side)), |ui| {
                ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)), |ui| {
                    ui.set_clip_rect(rect.intersect(ui.clip_rect()));
                    self.pane_ui(ui, side, &mut v, pal, active, &mut out);
                });
            });
        }
        let low = Rect::from_min_max(pos2(r.left(), mid + 2.0), r.max);
        ui.scope_builder(UiBuilder::new().max_rect(low).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_clip_rect(low.intersect(ui.clip_rect()));
            self.bottom_ui(ui, &mut v, pal);
        });
        self.dragging(ui, &mut v, window, &mut out);
        // Im Dialog gehört eine hineingezogene Datei dem Dialog (Import)
        if free {
            self.take_dropped(ui, r);
        }
        if keys && ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::P)) {
            out.push(Action::Terminal);
        }
        if keys && ui.ctx().memory(|m| m.focused()).is_none() && !egui::Popup::is_any_open(ui.ctx()) {
            if let Some(side) = v.focus {
                self.keys(ui, side, &mut v, &mut out);
            }
        }
        // Scheitert es bei vielen Dateien gleichzeitig, bleibt es bei einem Fenster
        let mut failed = std::mem::take(&mut self.messages);
        if !failed.is_empty() {
            let more = failed.len().saturating_sub(MESSAGES);
            failed.truncate(MESSAGES);
            if more > 0 {
                failed.push(tf("und {} weitere, siehe Protokoll", "and {} more, see the log", &[&more.to_string()]));
            }
            out.push(Action::Error(failed.join("\n")));
        }
        self.view = v;
        out
    }

    fn status_bar(&mut self, ui: &mut Ui, r: Rect, pal: &Palette, out: &mut Vec<Action>) {
        let failed = self.failure_text().map(str::to_string);
        ui.painter().rect_filled(r, 0.0, if failed.is_some() { pal.danger.gamma_multiply(0.18) } else { pal.panel });
        ui.scope_builder(UiBuilder::new().max_rect(r.shrink2(vec2(8.0, 5.0))).layout(Layout::right_to_left(Align::Center)), |ui| {
            if failed.is_some() {
                if ui_util::icon_button_w(ui, Glyph::Key, t("Andere Anmeldung...", "Other sign-in..."), true, 100.0).clicked() {
                    out.push(Action::Login);
                }
                if ui_util::icon_button_w(ui, Glyph::Refresh, t("Neu verbinden", "Reconnect"), true, 100.0).clicked() {
                    out.push(Action::Reconnect);
                }
            } else {
                ui.spinner();
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let text = failed.unwrap_or_else(|| tf("Verbindung zu {} wird aufgebaut ...", "Connecting to {} ...", &[self.host()]));
                let short = text.lines().next().unwrap_or_default().to_string();
                ui.add(egui::Label::new(short).truncate()).on_hover_text(text);
            });
        });
    }

    fn pane_ui(&mut self, ui: &mut Ui, side: Side, v: &mut ViewState, pal: &Palette, active: bool, out: &mut Vec<Action>) {
        let dark = pal.dark;
        let usable = side == Side::Local || self.connected();
        // Kopf: wo man ist
        let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
        ui.painter().add(frameject::theme::bar(head, if active { pal.dock_header_active } else { pal.dock_header }, pal));
        icons::paint(ui.painter(), Rect::from_min_size(head.min + vec2(5.0, 3.0), vec2(16.0, 16.0)), if side == Side::Local { Glyph::Monitor } else { Glyph::Server }, dark);
        let title = match side {
            Side::Local => t("Dieser PC", "This PC").to_string(),
            Side::Remote => {
                let who = if self.user().is_empty() || self.settings.anonymous { String::new() } else { format!("{}@", self.user()) };
                let proto = if self.settings.proto == TransferProto::Sftp { "SFTP" } else { self.settings.proto.label().split(' ').next().unwrap_or_default() };
                format!("{who}{} ({proto})", self.host())
            }
        };
        ui.painter().with_clip_rect(head).text(pos2(head.left() + 26.0, head.center().y), Align2::LEFT_CENTER, title, FontId::proportional(13.0), pal.text);
        // Werkzeuge und Adresse
        ui.add_enabled_ui(usable, |ui| {
            ui.allocate_ui_with_layout(vec2(ui.available_width(), BAR), Layout::left_to_right(Align::Center), |ui| {
                ui.add_space(3.0);
                ui.spacing_mut().item_spacing.x = 2.0;
                if ui_util::tool_button(ui, Glyph::ArrowUp, "", false).on_hover_text(t("Ordner darüber (Rück)", "Parent folder (Backspace)")).clicked() {
                    self.up(side);
                }
                if side == Side::Local && ui_util::tool_button(ui, Glyph::Drive, "", false).on_hover_text(t("Laufwerke", "Drives")).clicked() {
                    self.go(side, "");
                }
                if ui_util::tool_button(ui, Glyph::Refresh, "", false).on_hover_text(t("Aktualisieren (F5)", "Refresh (F5)")).clicked() {
                    self.refresh(side);
                }
                if ui_util::tool_button(ui, Glyph::Add, "", false).on_hover_text(t("Neuer Ordner (F7)", "New folder (F7)")).clicked() {
                    out.push(Action::NewFolder(side));
                }
                let some = !self.pane(side).selected.is_empty() && self.connected();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(3.0);
                    let (g, text) = match side {
                        Side::Local => (Glyph::ArrowUp, t("Hochladen", "Upload")),
                        Side::Remote => (Glyph::ArrowDown, t("Herunterladen", "Download")),
                    };
                    if ui.add_enabled_ui(some, |ui| ui_util::tool_button(ui, g, text, false)).inner.on_hover_text(t("Auswahl auf die andere Seite übertragen", "Transfer selection to the other side")).clicked() && some {
                        self.transfer_selected(side);
                    }
                    if side == Side::Remote {
                        let r = ui.add_enabled_ui(self.has_shell(), |ui| ui_util::tool_button(ui, Glyph::Terminal, "", false)).inner;
                        let r = r.on_hover_text(t("Terminal in diesem Ordner öffnen (Strg+P)", "Open terminal in this folder (Ctrl+P)")).on_disabled_hover_text(t("Ein Terminal gibt es nur bei SFTP.", "A terminal is only available with SFTP."));
                        if r.clicked() && self.has_shell() {
                            out.push(Action::Terminal);
                        }
                    }
                    let w = ui.available_width() - 4.0;
                    let mut text = std::mem::take(&mut self.pane_mut(side).address);
                    let resp = ui.add(egui::TextEdit::singleline(&mut text).desired_width(w).hint_text(if side == Side::Local { t("Laufwerke", "Drives") } else { "" }));
                    if resp.lost_focus() {
                        if ui.input(|i| i.key_pressed(Key::Enter)) {
                            self.go(side, &text);
                        } else {
                            text = self.pane(side).path.clone();
                        }
                    }
                    self.pane_mut(side).address = text;
                });
            });
        });
        self.list(ui, side, v, pal, out);
    }

    fn list(&mut self, ui: &mut Ui, side: Side, v: &mut ViewState, pal: &Palette, out: &mut Vec<Action>) {
        let area = Rect::from_min_max(ui.cursor().min, ui.max_rect().max);
        let body = Rect::from_min_max(area.min, pos2(area.right(), area.bottom() - 20.0));
        ui.painter().rect_filled(body, 0.0, pal.grid_bg);
        // Freie Fläche: Klick hebt die Auswahl auf, rechts das Menü des Ordners
        let back = ui.interact(body, ui.scope_id().with("back"), Sense::click());
        if back.clicked() {
            let p = self.pane_mut(side);
            p.selected.clear();
            p.cursor.take_if(|c| c == PARENT);
        }
        back.context_menu(|ui| self.menu(ui, side, false, out));
        let rights = side == Side::Remote && !self.settings.proto.is_dav();
        let heads: Vec<&str> = {
            let mut h = vec![t("Name", "Name"), t("Größe", "Size"), t("Geändert", "Modified")];
            if rights {
                h.extend([t("Rechte", "Rights"), t("Besitzer", "Owner")]);
            }
            h
        };
        let parts: &[f32] = if rights { &[3.4, 1.1, 1.9, 1.2, 1.4] } else { &[3.6, 1.2, 2.0] };
        let (entries, selected) = (self.pane(side).entries.clone(), self.pane(side).selected.clone());
        // Dateien mit Punkt am Anfang sind auf dem Server normal und bleiben sichtbar
        let rows: Vec<usize> = (0..entries.len()).filter(|i| self.pane(side).shows(&entries[*i])).collect();
        let parent = self.parent_dir(side);
        let (first, on_parent) = (usize::from(parent.is_some()), self.pane(side).on_parent());
        let (mut to_parent, mut go_up) = (false, false);
        let sort = self.pane(side).sort;
        let (mut clicked, mut opened, mut menu_on, mut sorted, mut drag_on) = (None, None, None, None, None);
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let dragging = v.drag;
        let mut drop_row = None;
        let scroll = v.scroll.take_if(|(s, _)| *s == side).map(|(_, row)| row);
        ui.scope_builder(UiBuilder::new().max_rect(body.shrink(1.0)).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_clip_rect(body.intersect(ui.clip_rect()));
            let mut b = table(ui, if rights { "files_rights" } else { "files" }, columns(body.width() - 14.0, parts), body.height() - 26.0)
                .sense(Sense::click_and_drag())
                .drag_to_scroll(egui::containers::scroll_area::DragScroll::Never);
            if let Some(i) = scroll {
                b = b.scroll_to_row(i, None);
            }
            b.header(22.0, |mut head| {
                for (i, name) in heads.iter().enumerate() {
                    head.col(|ui| {
                        if head_cell(ui, pal, name, (sort.0 == i).then_some(sort.1)).clicked() {
                            sorted = Some(i);
                        }
                    });
                }
            })
            .body(|tb| {
                tb.rows(ROW, rows.len() + first, |mut row| {
                    let Some(i) = row.index().checked_sub(first).map(|r| rows[r]) else {
                        row.set_selected(on_parent);
                        row.col(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                            icons::paint(ui.painter(), r, Glyph::FolderUp, pal.dark);
                            ui.add(egui::Label::new(t("Übergeordnetes Verzeichnis", "Parent directory")).selectable(false).truncate());
                        });
                        for _ in 1..heads.len() {
                            row.col(|_| {});
                        }
                        let r = row.response();
                        to_parent |= r.clicked();
                        go_up |= r.double_clicked();
                        // Über dem Laufwerk liegt nur die Liste der Laufwerke
                        if let Some(dir) = parent.as_ref().filter(|d| !d.is_empty() && dragging.is_some() && pointer.is_some_and(|p| r.rect.contains(p))) {
                            drop_row = Some((r.rect, dir.clone()));
                        }
                        r.context_menu(|ui| self.menu(ui, side, false, out));
                        return;
                    };
                    let e = &entries[i];
                    row.set_selected(selected.contains(&e.name));
                    row.col(|ui| {
                        let g = if e.is_drive { Glyph::Drive } else if e.is_dir { Glyph::Folder } else { Glyph::Clear };
                        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                        icons::paint(ui.painter(), r, g, pal.dark);
                        let mut text = RichText::new(&e.name);
                        if e.hidden || (e.is_link && !selected.contains(&e.name)) {
                            text = text.color(pal.text_weak);
                        }
                        ui.add(egui::Label::new(text).selectable(false).truncate());
                    });
                    row.col(|ui| {
                        if !e.is_dir {
                            text_cell(ui, &files::size_list(e.size));
                        }
                    });
                    row.col(|ui| text_cell(ui, &files::date(&e.modified)));
                    if rights {
                        row.col(|ui| text_cell(ui, &e.attrib));
                        row.col(|ui| text_cell(ui, &if e.group.is_empty() { e.owner.clone() } else { format!("{} {}", e.owner, e.group) }));
                    }
                    let r = row.response();
                    if r.clicked() {
                        clicked = Some(i);
                    }
                    if r.double_clicked() {
                        opened = Some(i);
                    }
                    if r.drag_started_by(egui::PointerButton::Primary) && !e.is_drive {
                        drag_on = Some(i);
                    }
                    if r.secondary_clicked() {
                        menu_on = Some(i);
                    }
                    if dragging.is_some() && e.is_dir && !e.is_drive && pointer.is_some_and(|p| r.rect.contains(p)) && (dragging != Some(side) || !selected.contains(&e.name)) {
                        drop_row = Some((r.rect, e.name.clone()));
                    }
                    r.context_menu(|ui| self.menu(ui, side, true, out));
                });
            });
        });
        if let Some((rect, name)) = drop_row {
            ui.painter().with_clip_rect(body).rect_stroke(rect.shrink(0.5), 2.0, Stroke::new(1.5, pal.accent), StrokeKind::Inside);
            v.drop_row = Some((side, name));
        }
        if dragging.is_some_and(|d| d != side) && pointer.is_some_and(|p| body.contains(p)) {
            ui.painter().rect_stroke(body.shrink(1.0), 0.0, Stroke::new(1.5, pal.accent), StrokeKind::Inside);
        }
        let mods = ui.input(|i| i.modifiers);
        let pane = self.pane_mut(side);
        if let Some(c) = sorted {
            pane.sort = if pane.sort.0 == c { (c, !pane.sort.1) } else { (c, true) };
            pane.sort_entries();
        }
        if let Some(i) = clicked {
            click(pane, i, mods);
        }
        if to_parent {
            pane.selected.clear();
            pane.cursor = Some(PARENT.into());
        }
        // Rechts oder ziehen auf etwas nicht Gewähltes wählt genau das
        for i in [menu_on, drag_on].into_iter().flatten() {
            if pane.entries.get(i).is_some_and(|e| !pane.selected.contains(&e.name)) {
                click(pane, i, Modifiers::NONE);
            }
        }
        if drag_on.is_some() {
            v.drag = Some(side);
        }
        if let Some(e) = opened.and_then(|i| self.pane(side).entries.get(i).cloned()) {
            self.open(side, &e);
        }
        if go_up {
            self.up(side);
        }
        self.list_state(ui, side, body, pal);
        // Fußzeile
        let foot = Rect::from_min_max(pos2(area.left(), body.bottom()), area.max);
        ui.painter().rect_filled(foot, 0.0, pal.status);
        ui.painter().with_clip_rect(foot).text(pos2(foot.left() + 6.0, foot.center().y), Align2::LEFT_CENTER, summary(self.pane(side)), FontId::proportional(12.0), pal.text_weak);
    }

    /// Leerer Ordner, Fehler, Laden
    fn list_state(&self, ui: &Ui, side: Side, body: Rect, pal: &Palette) {
        let p = self.pane(side);
        if p.loading {
            egui::Spinner::new().paint_at(ui, Rect::from_center_size(pos2(body.right() - 26.0, body.top() + 42.0), vec2(18.0, 18.0)));
        }
        let text = match (&p.error, p.entries.is_empty()) {
            (Some(e), _) => e.clone(),
            (None, true) if !p.loading && (side == Side::Local || self.connected()) => t("Der Ordner ist leer.", "The folder is empty.").into(),
            _ => return,
        };
        let galley = ui.painter().layout(text, FontId::proportional(13.0), if p.error.is_some() { pal.danger } else { pal.text_weak }, body.width() - 30.0);
        let at = if p.entries.is_empty() { Align2::CENTER_CENTER.align_size_within_rect(galley.size(), body).min } else { pos2(body.left() + 10.0, body.bottom() - galley.size().y - 6.0) };
        ui.painter().rect_filled(Rect::from_min_size(at, galley.size()).expand(4.0), 2.0, pal.grid_bg);
        ui.painter().galley(at, galley, pal.text);
    }

    pub fn transfer_selected(&mut self, from: Side) {
        let items = self.pane(from).chosen();
        self.transfer(from, &items, None);
    }

    /// Doppelklick oder Enter: Ordner öffnen, Textdateien im Editor, alles andere übertragen
    fn open(&mut self, side: Side, e: &FileEntry) {
        if e.is_drive {
            self.go(side, &e.name);
        } else if e.is_dir {
            self.enter(side, &e.name);
        } else if Self::is_text(e) {
            self.edit(side, e);
        } else {
            self.transfer(side, std::slice::from_ref(e), None);
        }
    }

    fn keys(&mut self, ui: &mut Ui, side: Side, v: &mut ViewState, out: &mut Vec<Action>) {
        let hit = |m: Modifiers, k: Key| ui.input_mut(|i| i.consume_key(m, k));
        let none = Modifiers::NONE;
        if hit(none, Key::Tab) {
            v.focus = Some(other(side));
        }
        if hit(Modifiers::CTRL, Key::A) {
            let p = self.pane_mut(side);
            p.selected = p.entries.iter().filter(|e| !e.is_drive && p.shows(e)).map(|e| e.name.clone()).collect();
        }
        if hit(none, Key::F5) {
            self.refresh(side);
        }
        if hit(none, Key::Backspace) {
            self.up(side);
        }
        if hit(none, Key::F7) {
            out.push(Action::NewFolder(side));
        }
        let one = self.pane(side).chosen();
        if hit(none, Key::F2) {
            if let [e] = one.as_slice() {
                out.push(Action::Rename(side, e.name.clone()));
            }
        }
        if hit(none, Key::F4) {
            if let [e] = one.as_slice() {
                self.edit(side, e);
            }
        }
        if hit(none, Key::Delete) && !one.is_empty() {
            out.push(Action::Delete(side));
        }
        if hit(none, Key::Enter) {
            match one.as_slice() {
                [e] => {
                    let e = e.clone();
                    self.open(side, &e);
                }
                [] if self.pane(side).on_parent() => self.up(side),
                [] => {}
                _ => self.transfer_selected(side),
            }
        }
        let now = ui.input(|i| i.time);
        let up = self.parent_dir(side).is_some();
        let page = ((v.rects[idx(side)].height() - 90.0) / ROW).max(1.0) as isize;
        let p = self.pane_mut(side);
        for (k, by) in [(Key::ArrowDown, 1), (Key::ArrowUp, -1), (Key::PageDown, page), (Key::PageUp, -page), (Key::Home, isize::MIN / 2), (Key::End, isize::MAX / 2)] {
            let shift = ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, k));
            if shift || ui.input_mut(|i| i.consume_key(none, k)) {
                if let Some(row) = step(p, up, by, shift) {
                    v.scroll = Some((side, row));
                }
            }
        }
        // Buchstaben springen zum nächsten passenden Namen
        let text: String = ui.input(|i| i.events.iter().filter_map(|e| if let egui::Event::Text(s) = e { Some(s.as_str()) } else { None }).collect());
        if !text.trim().is_empty() {
            if now - v.typed.1 > 1.0 {
                v.typed.0.clear();
            }
            v.typed.0 += &text.to_lowercase();
            v.typed.1 = now;
            if let Some(i) = p.entries.iter().position(|e| p.shows(e) && e.name.to_lowercase().starts_with(&v.typed.0)) {
                click(p, i, none);
                let row = p.entries[..i].iter().filter(|e| p.shows(e)).count() + usize::from(up);
                v.scroll = Some((side, row));
            }
        }
    }

    // ---- Menüs -----------------------------------------------------------------

    fn menu(&mut self, ui: &mut Ui, side: Side, on_row: bool, out: &mut Vec<Action>) {
        use crate::mainui::{mi, mi_enabled};
        ui.set_min_width(190.0);
        let sel = self.pane(side).chosen();
        let on = self.connected();
        if on_row && !sel.is_empty() {
            let drive = sel.iter().any(|e| e.is_drive);
            let (g, text) = if side == Side::Local { (Glyph::ArrowUp, t("Hochladen", "Upload")) } else { (Glyph::ArrowDown, t("Herunterladen", "Download")) };
            if mi_enabled(ui, g, text, on && !drive) {
                self.transfer_selected(side);
            }
            if let [e] = sel.as_slice() {
                let file = !e.is_dir && !drive && (on || side == Side::Local);
                if mi_enabled(ui, Glyph::Edit, t("Bearbeiten (F4)", "Edit (F4)"), file) {
                    self.edit(side, e);
                }
                if mi_enabled(ui, Glyph::AppWindow, t("Mit Windows-Programm öffnen", "Open with Windows program"), file) {
                    self.edit_outside(side, e);
                }
            }
            if let ([e], true) = (sel.as_slice(), side == Side::Local) {
                if mi_enabled(ui, Glyph::Open, t("Im Explorer zeigen", "Show in Explorer"), !drive) {
                    let p = std::path::Path::new(&self.local.path).join(&e.name);
                    let _ = crate::winutil::shell_execute(&crate::winutil::windows_file("explorer.exe").display().to_string(), &format!("/select,\"{}\"", p.display()), "", false, true);
                }
            }
            ui.separator();
            if mi_enabled(ui, Glyph::Edit, t("Umbenennen (F2)", "Rename (F2)"), sel.len() == 1 && !drive && (on || side == Side::Local)) {
                out.push(Action::Rename(side, sel[0].name.clone()));
            }
            if mi_enabled(ui, Glyph::Delete, t("Löschen (Entf)", "Delete (Del)"), !drive && (on || side == Side::Local)) {
                out.push(Action::Delete(side));
            }
            if side == Side::Remote && !self.settings.proto.is_dav() && mi_enabled(ui, Glyph::Lock, t("Rechte ändern...", "Change rights..."), on) {
                out.push(Action::Rights);
            }
            if mi(ui, Glyph::Copy, t("Pfad kopieren", "Copy path")) {
                let paths: Vec<String> = sel
                    .iter()
                    .map(|e| match side {
                        Side::Local => std::path::Path::new(&self.local.path).join(&e.name).display().to_string(),
                        Side::Remote => transfer_core::remote::remote_join(&self.remote.path, &e.name),
                    })
                    .collect();
                ui.ctx().copy_text(paths.join("\r\n"));
            }
            ui.separator();
        }
        if mi_enabled(ui, Glyph::Add, t("Neuer Ordner (F7)", "New folder (F7)"), if side == Side::Local { !self.local.path.is_empty() } else { on }) {
            out.push(Action::NewFolder(side));
        }
        if mi_enabled(ui, Glyph::Refresh, t("Aktualisieren (F5)", "Refresh (F5)"), side == Side::Local || on) {
            self.refresh(side);
        }
        if side == Side::Remote && mi_enabled(ui, Glyph::Terminal, t("Terminal in diesem Ordner (Strg+P)", "Terminal in this folder (Ctrl+P)"), self.has_shell()) {
            out.push(Action::Terminal);
        }
        if side == Side::Local {
            let g = if self.local.hide_hidden { Glyph::Eye } else { Glyph::Check };
            if mi(ui, g, t("Versteckte Dateien zeigen", "Show hidden files")) {
                self.local.set_hide_hidden(!self.local.hide_hidden);
            }
        }
    }

    // ---- Ziehen ----------------------------------------------------------------

    fn dragging(&mut self, ui: &mut Ui, v: &mut ViewState, window: isize, out: &mut Vec<Action>) {
        let Some(from) = v.drag else { return };
        let (down, pos, esc) = ui.input(|i| (i.pointer.primary_down(), i.pointer.interact_pos(), i.key_pressed(Key::Escape)));
        if esc {
            v.drag = None;
            return;
        }
        if down {
            // Draußen übernimmt Windows (Explorer, Desktop, andere Programme)
            if drag::cursor_outside(window) {
                v.drag = None;
                match self.drag_source(from) {
                    Ok(Some(src)) => {
                        if let drag::Outcome::Failed(e) = drag::run(src) {
                            out.push(Action::Error(e));
                        }
                        drag::release_button(window);
                    }
                    Ok(None) => {}
                    Err(e) => out.push(Action::Error(e)),
                }
                return;
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
            if let Some(p) = pos {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                let sel = self.pane(from).chosen();
                let text = match sel.as_slice() {
                    [e] => e.name.clone(),
                    s => tf("{} Einträge", "{} items", &[&s.len().to_string()]),
                };
                egui::Area::new(egui::Id::unique("transfer_dragtip")).order(egui::Order::Tooltip).fixed_pos(p + vec2(14.0, 10.0)).show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(text));
                });
            }
            return;
        }
        v.drag = None;
        let Some(p) = pos else { return };
        let to = other(from);
        if v.rects[idx(to)].contains(p) {
            let into = v.drop_row.as_ref().filter(|(s, _)| *s == to).map(|(_, n)| n.clone());
            let items = self.pane(from).chosen();
            self.transfer(from, &items, into.as_deref());
        } else if let Some((_, folder)) = v.drop_row.take().filter(|(s, _)| *s == from) {
            let names: Vec<String> = self.pane(from).chosen().into_iter().map(|e| e.name).collect();
            out.push(Action::Move { side: from, names, folder });
        }
    }

    /// Dateien aus dem Explorer: in den offenen Ordner des Servers
    fn take_dropped(&mut self, ui: &Ui, r: Rect) {
        let paths: Vec<std::path::PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !paths.is_empty() {
            self.upload_paths(&paths, None);
        }
        if ui.input(|i| !i.raw.hovered_files.is_empty()) && self.connected() {
            let text = tf("Hier loslassen: hochladen nach {}", "Drop here: upload to {}", &[&self.remote.path]);
            let g = ui.painter().layout(text, FontId::proportional(16.0), Color32::WHITE, r.width() * 0.6);
            let at = Align2::CENTER_CENTER.align_size_within_rect(g.size(), r);
            ui.painter().rect_filled(at.expand(14.0), 6.0, Color32::from_black_alpha(190));
            ui.painter().galley(at.min, g, Color32::WHITE);
        }
    }

    // ---- Warteschlange und Protokoll -------------------------------------------

    fn bottom_ui(&mut self, ui: &mut Ui, v: &mut ViewState, pal: &Palette) {
        let open = self.queue.iter().filter(|i| matches!(i.state, ItemState::Waiting | ItemState::Running)).count();
        let failed: Vec<u64> = self.queue.iter().filter(|i| matches!(i.state, ItemState::Failed(_))).map(|i| i.id).collect();
        ui.allocate_ui_with_layout(vec2(ui.available_width(), BAR), Layout::left_to_right(Align::Center), |ui| {
            ui.add_space(4.0);
            let mut tab = usize::from(v.show_log);
            let queue = if open > 0 { format!("{} ({open})", t("Warteschlange", "Queue")) } else { t("Warteschlange", "Queue").to_string() };
            if crate::dialogs::proto_ui::tab_strip(ui, &mut tab, &[&queue, t("Protokoll", "Log")]) {
                v.show_log = tab == 1;
            }
            ui.add_space(10.0);
            if v.show_log {
                if ui_util::tool_button(ui, Glyph::Copy, t("Kopieren", "Copy"), false).clicked() {
                    ui.ctx().copy_text(self.log.iter().map(|l| l.1.as_str()).collect::<Vec<_>>().join("\r\n"));
                }
                if ui_util::tool_button(ui, Glyph::Clear, t("Leeren", "Clear"), false).clicked() {
                    self.log.clear();
                }
                return;
            }
            let (g, text) = if self.paused { (Glyph::Connect, t("Fortsetzen", "Resume")) } else { (Glyph::Pause, t("Anhalten", "Pause")) };
            if ui.add_enabled_ui(open > 0 || self.paused, |ui| ui_util::tool_button(ui, g, text, false)).inner.clicked() {
                self.set_paused(!self.paused);
            }
            let sel: Vec<u64> = v.queue_sel.iter().copied().collect();
            if ui.add_enabled_ui(!sel.is_empty(), |ui| ui_util::tool_button(ui, Glyph::Delete, t("Entfernen", "Remove"), false)).inner.clicked() {
                self.drop_items(&sel);
                v.queue_sel.clear();
            }
            if ui.add_enabled_ui(!failed.is_empty(), |ui| ui_util::tool_button(ui, Glyph::Refresh, t("Gescheiterte wiederholen", "Retry failed"), false)).inner.clicked() {
                self.retry(&failed);
            }
            if ui.add_enabled_ui(self.queue.len() > open, |ui| ui_util::tool_button(ui, Glyph::Check, t("Erledigte entfernen", "Remove finished"), false)).inner.clicked() {
                self.clear_done();
            }
        });
        let area = Rect::from_min_max(ui.cursor().min, ui.max_rect().max);
        ui.painter().rect_filled(area, 0.0, pal.grid_bg);
        if v.show_log {
            self.log_ui(ui, area, pal);
        } else {
            self.queue_ui(ui, area, v, pal);
        }
    }

    fn log_ui(&self, ui: &mut Ui, area: Rect, pal: &Palette) {
        ui.scope_builder(UiBuilder::new().max_rect(area.shrink2(vec2(6.0, 2.0))), |ui| {
            let h = ui.text_style_height(&egui::TextStyle::Monospace);
            egui::ScrollArea::vertical().id_salt("transfer_log").stick_to_bottom(true).auto_shrink([false, false]).show_rows(ui, h, self.log.len(), |ui, range| {
                for (k, text) in self.log.range(range) {
                    let c = match k {
                        LogKind::Error => pal.danger,
                        LogKind::Success => pal.ok,
                        LogKind::Command => pal.label_blue,
                        LogKind::Reply => pal.text_weak,
                        LogKind::Info => pal.text,
                    };
                    ui.add(egui::Label::new(RichText::new(text).monospace().color(c)).truncate());
                }
            });
        });
    }

    fn queue_ui(&mut self, ui: &mut Ui, area: Rect, v: &mut ViewState, pal: &Palette) {
        if self.queue.is_empty() {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, t("Dateien auf die andere Seite ziehen oder doppelt anklicken, um sie zu übertragen.", "Drag files to the other side or double-click them to transfer."), FontId::proportional(13.0), pal.text_weak);
            return;
        }
        let heads = [t("Name", "Name"), t("Ziel", "Target"), t("Größe", "Size"), t("Fortschritt", "Progress"), t("Status", "Status")];
        let mut clicked = None;
        ui.scope_builder(UiBuilder::new().max_rect(area.shrink(1.0)), |ui| {
            ui.set_clip_rect(area.intersect(ui.clip_rect()));
            table(ui, "transfer_queue", columns(area.width() - 14.0, &[2.4, 3.0, 1.0, 2.0, 2.6]), area.height() - 26.0)
                .header(22.0, |mut head| {
                    for name in heads {
                        head.col(|ui| {
                            head_cell(ui, pal, name, None);
                        });
                    }
                })
                .body(|tb| {
                    tb.rows(ROW, self.queue.len(), |mut row| {
                        let i = &self.queue[row.index()];
                        row.set_selected(v.queue_sel.contains(&i.id));
                        row.col(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                            icons::paint(ui.painter(), r, if i.dir == Direction::Upload { Glyph::ArrowUp } else { Glyph::ArrowDown }, pal.dark);
                            text_cell(ui, &i.name());
                        });
                        row.col(|ui| text_cell(ui, &if i.dir == Direction::Upload { i.remote.clone() } else { i.local.display().to_string() }));
                        row.col(|ui| {
                            if !i.is_dir {
                                text_cell(ui, &files::size_list(i.size));
                            }
                        });
                        row.col(|ui| {
                            if i.state == ItemState::Running {
                                let p = percent(i.done, i.total);
                                let r = ui.max_rect().shrink2(vec2(2.0, 4.0));
                                ui.painter().rect_filled(r, 2.0, pal.input_bg);
                                ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width() * p, r.height())), 2.0, pal.accent.gamma_multiply(0.55));
                                ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, pal.border), StrokeKind::Inside);
                                ui.painter().text(r.center(), Align2::CENTER_CENTER, format!("{:.0} %", (p * 100.0).floor()), FontId::proportional(11.5), pal.text);
                            }
                        });
                        row.col(|ui| {
                            let (text, c) = match &i.state {
                                ItemState::Waiting if self.paused => (t("Angehalten", "Paused").to_string(), pal.text_weak),
                                ItemState::Waiting => (t("Wartet", "Waiting").to_string(), pal.text_weak),
                                ItemState::Running => {
                                    let mut s = if i.speed > 0.0 { files::speed(i.speed) } else { t("Läuft", "Running").to_string() };
                                    if let Some(rest) = remaining(i.done, i.total, i.speed) {
                                        s += &tf(", noch {}", ", {} left", &[&rest]);
                                    }
                                    if i.is_dir && !i.file.is_empty() {
                                        s = format!("{}: {s}", i.file);
                                    }
                                    (s, pal.text)
                                }
                                ItemState::Done => (t("Fertig", "Done").to_string(), pal.ok),
                                ItemState::Skipped => (t("Übersprungen", "Skipped").to_string(), pal.text_weak),
                                ItemState::Failed(e) => (e.clone(), pal.danger),
                            };
                            let l = ui.add(egui::Label::new(RichText::new(text.lines().next().unwrap_or_default()).color(c)).selectable(false).truncate());
                            if matches!(i.state, ItemState::Failed(_)) {
                                l.on_hover_text(text);
                            }
                        });
                        if row.response().clicked() {
                            clicked = Some(i.id);
                        }
                    });
                });
        });
        if let Some(id) = clicked {
            let add = ui.input(|i| i.modifiers.ctrl);
            if add && v.queue_sel.remove(&id) {
                return;
            }
            if !add {
                v.queue_sel.clear();
            }
            v.queue_sel.insert(id);
        }
    }
}

/// "3 Ordner, 12 Dateien (4,1 MB)", mit Auswahl deren Anzahl und Größe
fn summary(p: &PaneState) -> String {
    let sel = p.chosen();
    let all: Vec<FileEntry> = p.entries.iter().filter(|e| p.shows(e)).cloned().collect();
    let list = if sel.is_empty() { &all } else { &sel };
    let dirs = list.iter().filter(|e| e.is_dir).count();
    let bytes: u64 = list.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
    let text = tf("{} Ordner, {} Dateien ({})", "{} folders, {} files ({})", &[&dirs.to_string(), &(list.len() - dirs).to_string(), &files::size_total(bytes)]);
    if sel.is_empty() { text } else { format!("{}: {text}", t("Gewählt", "Selected")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_row_comes_first() {
        let e = |n: &str, hidden| FileEntry { name: n.into(), hidden, ..Default::default() };
        let mut p = PaneState { entries: std::sync::Arc::new(vec![e("a", false), e("b", true), e("c", false)]), hide_hidden: true, ..Default::default() };
        let at = |p: &PaneState| p.cursor.clone().unwrap();
        assert_eq!((step(&mut p, true, 1, false), at(&p)), (Some(1), "a".into()));
        assert_eq!((step(&mut p, true, -1, false), p.on_parent()), (Some(0), true));
        step(&mut p, true, 2, false);
        assert_eq!(at(&p), "c", "Verstecktes zählt nicht mit");
        // Umschalt bis ganz oben lässt die Auswahl stehen, auch die versteckte Datei bleibt draußen
        step(&mut p, true, -1, true);
        step(&mut p, true, -1, true);
        assert_eq!(p.chosen().iter().map(|e| e.name.as_str()).collect::<String>(), "ac");
        click(&mut p, 0, Modifiers::NONE);
        click(&mut p, 2, Modifiers::SHIFT);
        assert_eq!(p.chosen().len(), 2);
        let mut empty = PaneState::default();
        assert_eq!(step(&mut empty, true, 1, false), Some(0));
        assert!(empty.on_parent());
        assert_eq!(step(&mut empty, false, 1, false), None);
    }

    #[test]
    fn selection_like_the_explorer() {
        let e = |n: &str| FileEntry { name: n.into(), ..Default::default() };
        let mut p = PaneState { entries: std::sync::Arc::new(["a", "b", "c", "d"].map(e).to_vec()), ..Default::default() };
        let sel = |p: &PaneState| p.selected.iter().cloned().collect::<String>();
        click(&mut p, 1, Modifiers::NONE);
        click(&mut p, 3, Modifiers::SHIFT);
        assert_eq!(sel(&p), "bcd");
        click(&mut p, 0, Modifiers::SHIFT);
        assert_eq!(sel(&p), "ab", "Umschalt zählt weiter vom ersten Klick");
        click(&mut p, 3, Modifiers::CTRL);
        assert_eq!(sel(&p), "abd");
        click(&mut p, 0, Modifiers::CTRL);
        assert_eq!(sel(&p), "bd");
        click(&mut p, 2, Modifiers::NONE);
        assert_eq!(sel(&p), "c");
    }

    #[test]
    fn progress_numbers() {
        assert_eq!(percent(5, 0), 0.0);
        assert_eq!(percent(50, 200), 0.25);
        assert_eq!(percent(300, 200), 1.0);
        assert_eq!(remaining(0, 100, 0.0), None);
        assert_eq!(remaining(0, 7200, 2.0).as_deref(), Some("01:00:00"));
    }
}
