//! Logbuch (Anzeigen > Logbuch): Einträge der Tabelle `Log` im gewählten Zeitraum,
//! sortierbar, löschen, als Textdatei speichern. Dazu kleine Tabellen-Helfer für alle Tabs.

use crate::app::{App, TabView};
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::model::{LogEntry, Protocol};
use crate::theme::Palette;
use crate::ui_util;
use chrono::NaiveDate;
use egui::{pos2, vec2, Align, Layout, Rect, Sense, Stroke, Ui};
use std::cell::Cell;
use std::rc::Rc;

// ---------------------------------------------------------------------------
// Gemeinsame Tabellen-Helfer (egui_extras::TableBuilder)

/// Kopfzelle wie im DataGridView: Fläche, Trennlinie, Text, optional Sortierpfeil.
pub(crate) fn head_cell(ui: &mut Ui, pal: &Palette, text: &str, sort: Option<bool>) -> egui::Response {
    let rect = ui.max_rect().expand2(vec2(4.0, 2.0));
    let resp = ui.interact(rect, ui.scope_id().with(("head", text)), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ColumnHeader, true, text));
    let fill = if resp.hovered() { pal.select_weak.gamma_multiply(0.45) } else { pal.grid_header };
    let p = ui.painter();
    p.rect_filled(rect, 0.0, fill);
    p.line_segment([rect.right_top(), rect.right_bottom()], Stroke::new(1.0, pal.grid_line));
    p.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, pal.grid_line));
    ui.add(egui::Label::new(text).selectable(false).truncate());
    if let Some(asc) = sort {
        let c = pos2(rect.right() - 10.0, rect.center().y);
        let pts = if asc {
            vec![c + vec2(-4.0, 2.0), c + vec2(4.0, 2.0), c + vec2(0.0, -3.0)]
        } else {
            vec![c + vec2(-4.0, -2.0), c + vec2(4.0, -2.0), c + vec2(0.0, 3.0)]
        };
        ui.painter().add(egui::Shape::convex_polygon(pts, pal.text_weak, Stroke::NONE));
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Text in einer Zelle, ohne Textauswahl (sonst schluckt das Label den Zeilenklick).
pub(crate) fn text_cell(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(text).selectable(false).truncate());
}

/// Häkchen in einer Zelle (nur Anzeige).
pub(crate) fn check_cell(ui: &mut Ui, pal: &Palette, on: bool) {
    let b = Rect::from_center_size(ui.max_rect().center(), vec2(12.0, 12.0));
    let p = ui.painter();
    p.rect(b, 2.0, if on { pal.accent } else { pal.input_bg }, Stroke::new(1.0, if on { pal.accent } else { pal.border }), egui::StrokeKind::Inside);
    if on {
        let w = Stroke::new(1.5, egui::Color32::WHITE);
        p.line_segment([b.left_center() + vec2(2.5, 0.0), b.center_bottom() + vec2(0.0, -3.0)], w);
        p.line_segment([b.center_bottom() + vec2(0.0, -3.0), b.right_top() + vec2(-2.5, 3.0)], w);
    }
}

/// Symbol in einer Zelle (16 px), danach optional Text.
pub(crate) fn glyph_cell(ui: &mut Ui, g: Glyph, dark: bool, text: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
    icons::paint(ui.painter(), r, g, dark);
    if !text.is_empty() {
        text_cell(ui, text);
    }
}

/// Zelle mit Icon-ID (wie im Baum, auch eigene Icons) und Text.
pub(crate) fn icon_cell(ui: &mut Ui, icon: &str, textures: &std::collections::HashMap<String, egui::TextureHandle>, dark: bool, text: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
    icons::paint_icon_id(ui, r, icon, textures, dark);
    if !text.is_empty() {
        text_cell(ui, text);
    }
}

/// Spaltenaufteilung: Anteile der verfügbaren Breite als Startbreite.
pub(crate) fn columns(total: f32, parts: &[f32]) -> Vec<egui_extras::Column> {
    let sum: f32 = parts.iter().sum();
    let n = parts.len();
    parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if i + 1 == n {
                egui_extras::Column::remainder().at_least(50.0).clip(true)
            } else {
                egui_extras::Column::initial((total * p / sum - 8.0).max(40.0)).at_least(30.0).resizable(true).clip(true)
            }
        })
        .collect()
}

/// Tabelle mit Standardeinstellungen (Zeilenklick, Zellen links/mittig).
pub(crate) fn table<'a>(ui: &'a mut Ui, id: &str, cols: Vec<egui_extras::Column>, height: f32) -> egui_extras::TableBuilder<'a> {
    let mut b = egui_extras::TableBuilder::new(ui)
        .id_salt(id.to_string())
        .striped(false)
        .resizable(true)
        .sense(Sense::click())
        .cell_layout(Layout::left_to_right(Align::Center))
        .auto_shrink([false, false])
        .min_scrolled_height(height.max(40.0))
        .max_scroll_height(height.max(40.0));
    for c in cols {
        b = b.column(c);
    }
    b
}

/// Symbol eines Protokolls (wie im Verbindungsbaum).
pub(crate) fn proto_glyph(p: Protocol) -> Glyph {
    icons::system_glyph(icons::icon_for_protocol(p)).unwrap_or(Glyph::Monitor)
}

/// Gespeicherter Zeitstempel ("%Y-%m-%d %H:%M:%S.fffffff") als "dd.MM.yyyy HH:mm:ss".
pub(crate) fn fmt_stamp(s: &str) -> String {
    let s2 = s.trim().replace('T', " ");
    let head = s2.get(..19).unwrap_or(&s2);
    match chrono::NaiveDateTime::parse_from_str(head, "%Y-%m-%d %H:%M:%S") {
        Ok(d) => d.format(&crate::i18n::date_time_format("%H:%M:%S")).to_string(),
        Err(_) => s.to_string(),
    }
}

/// Sortiert Indizes nach Spaltenschlüssel.
pub(crate) fn sort_view<T>(rows: &[T], view: &mut [usize], asc: bool, key: impl Fn(&T) -> String) {
    view.sort_by(|a, b| {
        let o = crate::app::natural_cmp(&key(&rows[*a]), &key(&rows[*b]));
        if asc { o } else { o.reverse() }
    });
}

// ---------------------------------------------------------------------------

pub(crate) fn parse_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), crate::i18n::date_format()).ok()
}

/// Datumsfeld dd.MM.yyyy mit Tagesschritt-Knöpfen; roter Rahmen bei ungültiger Eingabe.
pub(crate) fn date_field(ui: &mut Ui, pal: &Palette, value: &mut String) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let r = ui.add(egui::TextEdit::singleline(value).desired_width(86.0));
        if parse_date(value).is_none() {
            ui.painter().rect_stroke(r.rect.expand(1.0), 2.0, Stroke::new(1.0, pal.danger), egui::StrokeKind::Outside);
        }
        let step = |v: &mut String, d: i64| {
            if let Some(x) = parse_date(v) {
                *v = (x + chrono::Duration::days(d)).format(crate::i18n::date_format()).to_string();
            }
        };
        if ui.small_button("<").on_hover_text(t("Einen Tag zurück", "One day back")).clicked() {
            step(value, -1);
        }
        if ui.small_button(">").on_hover_text(t("Einen Tag vor", "One day forward")).clicked() {
            step(value, 1);
        }
    });
}

pub struct LogbookTab {
    rows: Vec<LogEntry>,
    view: Vec<usize>,
    start: String,
    end: String,
    sort_col: Option<usize>,
    sort_asc: bool,
    selected: Option<i64>,
    reload: Rc<Cell<bool>>,
    /// Geladener Zeitraum: neue Einträge laden ihn neu, halb getippte Datumsfelder zählen erst mit
    /// "Filtern"
    applied: Option<(String, String)>,
    /// Stand von `App::log_rev` beim Laden, und wann das war
    seen: u64,
    loaded: std::time::Instant,
    /// Tag, bis zu dem geladen wurde, wenn es der heutige war: um Mitternacht wandert er mit
    today: Option<NaiveDate>,
    /// Zeilen, die oben dazukamen, seit zuletzt gezeichnet wurde, und wie weit gescrollt war
    added: usize,
    scrolled: f32,
}

/// Zeilenhöhe der Tabelle
const ROW: f32 = 22.0;
/// Frühestens nach dieser Zeit lädt ein neuer Eintrag die Liste noch einmal
const PAUSE: std::time::Duration = std::time::Duration::from_secs(1);

impl LogbookTab {
    pub fn new(app: &App) -> Self {
        let today = chrono::Local::now().date_naive();
        let start = today.checked_sub_months(chrono::Months::new(1)).unwrap_or(today);
        let mut s = Self {
            rows: Vec::new(),
            view: Vec::new(),
            start: start.format(crate::i18n::date_format()).to_string(),
            end: today.format(crate::i18n::date_format()).to_string(),
            // Neueste oben, dort kommen neue Einträge dazu
            sort_col: Some(1),
            sort_asc: false,
            selected: None,
            reload: Rc::new(Cell::new(false)),
            applied: None,
            seen: 0,
            loaded: std::time::Instant::now(),
            today: None,
            added: 0,
            scrolled: 0.0,
        };
        s.load(app);
        s
    }

    fn range(&self) -> Option<(String, String)> {
        let a = parse_date(&self.start)?;
        let b = parse_date(&self.end)?;
        Some((format!("{} 00:00:00", a.format("%Y-%m-%d")), format!("{} 23:59:59.9999999", b.format("%Y-%m-%d"))))
    }

    fn load(&mut self, app: &App) {
        self.applied = self.range();
        self.today = parse_date(&self.end).filter(|d| *d == chrono::Local::now().date_naive());
        self.fetch(app);
        self.added = 0;
    }

    /// Neue Einträge seit dem letzten Laden, höchstens einmal je `PAUSE`.
    fn refresh(&mut self, app: &App, today: NaiveDate) {
        if self.seen == app.log_rev {
            return;
        }
        if let Some(wait) = PAUSE.checked_sub(self.loaded.elapsed()).filter(|w| !w.is_zero()) {
            return app.ctx.request_repaint_after(wait);
        }
        if let Some(old) = self.today.filter(|d| *d != today) {
            // Nur wenn das Feld nicht gerade geändert wird
            if parse_date(&self.end) == Some(old) {
                self.end = today.format(crate::i18n::date_format()).to_string();
            }
            if let Some((_, b)) = &mut self.applied {
                *b = format!("{} 23:59:59.9999999", today.format("%Y-%m-%d"));
            }
            self.today = Some(today);
        }
        let before = self.rows.len();
        self.fetch(app);
        self.added += self.rows.len().saturating_sub(before);
    }

    fn fetch(&mut self, app: &App) {
        self.rows = match &self.applied {
            Some((a, b)) => app.db.load_log(a, b),
            None => Vec::new(),
        };
        self.seen = app.log_rev;
        self.loaded = std::time::Instant::now();
        self.view = (0..self.rows.len()).collect();
        self.apply_sort();
    }

    fn apply_sort(&mut self) {
        let asc = self.sort_asc;
        match self.sort_col {
            Some(0) => sort_view(&self.rows, &mut self.view, asc, |e| e.class.clone()),
            // Geladen wird in der Reihenfolge, in der sie geschrieben wurden
            Some(1) if !asc => self.view.reverse(),
            Some(2) => sort_view(&self.rows, &mut self.view, asc, |e| e.message.clone()),
            _ => {}
        }
    }

    fn export(&self, app: &mut App) {
        let Some(path) = rfd::FileDialog::new().add_filter(t("Textdatei", "Text file"), &["txt"]).set_file_name(t("Logbuch.txt", "Logbook.txt")).save_file() else { return };
        let mut out = String::from("\u{feff}");
        for i in &self.view {
            let e = &self.rows[*i];
            out += &format!("{}\t{}\t{}\t{}\r\n", fmt_stamp(&e.date), e.class, e.message.replace(['\r', '\n'], " "), e.target);
        }
        match std::fs::write(&path, out) {
            Ok(()) => app.info(t("Textlog", "Text log"), &tf("{} Einträge gespeichert:\n{}", "{} entries saved:\n{}", &[&self.view.len().to_string(), &path.display().to_string()])),
            Err(e) => app.error(t("Textlog", "Text log"), &e.to_string()),
        }
    }
}

fn class_glyph(c: &str) -> Glyph {
    let c = c.to_ascii_lowercase();
    if c.starts_with("err") || c.starts_with("fatal") {
        Glyph::Error
    } else if c.starts_with("warn") {
        Glyph::Warning
    } else {
        Glyph::Info
    }
}

impl TabView for LogbookTab {
    fn title(&self) -> String {
        t("Logbuch", "Log book").to_string()
    }
    fn glyph(&self) -> Glyph {
        Glyph::Logbook
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        if self.reload.replace(false) {
            self.load(app);
        }
        self.refresh(app, chrono::Local::now().date_naive());
        let pal = app.pal;
        let dark = app.dark();
        egui::Panel::bottom("logbook_footer").frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 6, bottom: 0 })).show(ui, |ui| {
            ui.horizontal(|ui| {
                for label in [t("Startdatum", "Start date"), t("Enddatum", "End date")] {
                    ui.allocate_ui_with_layout(vec2(150.0, 16.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_width(150.0);
                        ui.label(label);
                    });
                }
            });
            ui.horizontal(|ui| {
                for v in [&mut self.start, &mut self.end] {
                    ui.allocate_ui_with_layout(vec2(150.0, 22.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_width(150.0);
                        date_field(ui, &pal, v);
                    });
                }
                let valid = self.range().is_some();
                if ui_util::why(ui_util::icon_button(ui, Glyph::Search, t("Filtern", "Filter"), valid), (!valid).then(|| t("Eines der beiden Daten ist ungültig.", "One of the two dates is invalid."))).clicked() {
                    self.load(app);
                }
                if ui_util::why(ui_util::icon_button(ui, Glyph::Delete, t("Löschen", "Delete"), valid), (!valid).then(|| t("Eines der beiden Daten ist ungültig.", "One of the two dates is invalid."))).clicked() {
                    if let Some((a, b)) = self.range() {
                        let flag = self.reload.clone();
                        let text = tf(
                            "Sollen alle Einträge vom {} bis {} gelöscht werden?",
                            "Delete all entries from {} to {}?",
                            &[&self.start, &self.end],
                        );
                        app.ask(t("Logbuch", "Log book"), &text, Box::new(move |app: &mut App| {
                            let n = app.db.delete_log_range(&a, &b);
                            app.status = tf("{} Einträge gelöscht", "{} entries deleted", &[&n.to_string()]);
                            flag.set(true);
                        }));
                    }
                }
                if ui_util::icon_button_w(ui, Glyph::Delete, t("Alles löschen", "Delete all"), true, 96.0).clicked() {
                    let flag = self.reload.clone();
                    app.ask(
                        t("Logbuch", "Log book"),
                        t("Sollen alle Einträge des Logbuchs gelöscht werden?", "Delete all entries of the log book?"),
                        Box::new(move |app: &mut App| {
                            let n = app.db.delete_log_all();
                            app.status = tf("{} Einträge gelöscht", "{} entries deleted", &[&n.to_string()]);
                            flag.set(true);
                        }),
                    );
                }
                if ui_util::why(ui_util::icon_button(ui, Glyph::News, "Textlog", !self.view.is_empty()), self.view.is_empty().then(|| t("Es gibt keine Einträge.", "There are no entries."))).clicked() {
                    self.export(app);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(egui::RichText::new(tf("{} Einträge", "{} entries", &[&self.view.len().to_string()])).color(pal.text_weak));
                });
            });
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            // Hinweiszeile
            let (hint, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
            ui.painter().rect(hint, 0.0, pal.grid_bg, Stroke::new(1.0, pal.grid_line), egui::StrokeKind::Inside);
            ui.painter().text(
                pos2(hint.left() + 8.0, hint.center().y),
                egui::Align2::LEFT_CENTER,
                t("Spalte anklicken zum Sortieren", "Click a column header to sort"),
                egui::TextStyle::Body.resolve(ui.style()),
                pal.text_weak,
            );
            let h = ui.available_height() - 26.0;
            let cols = columns(ui.available_width(), &[1.0, 1.0, 3.2]);
            let heads = [t("Typ", "Type"), t("Datum", "Date"), t("Nachricht", "Message")];
            let mut clicked_head: Option<usize> = None;
            let mut clicked_row: Option<i64> = None;
            egui::Frame::new().fill(pal.grid_bg).stroke(Stroke::new(1.0, pal.grid_line)).show(ui, |ui| {
                // Wer weiter unten liest, behält seine Zeilen im Blick, wenn oben neue dazukommen
                let shift = std::mem::take(&mut self.added) as f32 * (ROW + ui.spacing().item_spacing.y);
                let mut grid = table(ui, "logbook_table", cols, h);
                if shift > 0.0 && self.scrolled > 0.0 && self.sort_col == Some(1) && !self.sort_asc {
                    grid = grid.vertical_scroll_offset(self.scrolled + shift);
                }
                let out = grid
                    .header(24.0, |mut head| {
                        for (i, name) in heads.iter().enumerate() {
                            head.col(|ui| {
                                let s = if self.sort_col == Some(i) { Some(self.sort_asc) } else { None };
                                if head_cell(ui, &pal, name, s).clicked() {
                                    clicked_head = Some(i);
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(ROW, self.view.len(), |mut row| {
                            let e = &self.rows[self.view[row.index()]];
                            row.set_selected(self.selected == Some(e.id));
                            row.col(|ui| glyph_cell(ui, class_glyph(&e.class), dark, &e.class));
                            row.col(|ui| text_cell(ui, &fmt_stamp(&e.date)));
                            row.col(|ui| {
                                ui.add(egui::Label::new(e.message.replace(['\r', '\n'], " ")).selectable(false).truncate());
                            });
                            if row.response().clicked() {
                                clicked_row = Some(e.id);
                            }
                        });
                    });
                self.scrolled = out.state.offset().y;
            });
            if let Some(i) = clicked_head {
                if self.sort_col == Some(i) {
                    self.sort_asc = !self.sort_asc;
                } else {
                    self.sort_col = Some(i);
                    self.sort_asc = true;
                }
                self.apply_sort();
            }
            if clicked_row.is_some() {
                self.selected = clicked_row;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ein Eintrag erscheint von selbst, höchstens einmal je Sekunde, neueste oben, und um
    /// Mitternacht wandert das Enddatum mit; ein fremdes Enddatum bleibt.
    #[test]
    fn new_entries_appear() {
        let (_g, mut app) = crate::testutil::demo_app("logbook-live", None);
        app.log("Info", "eins", "T");
        let mut tab = LogbookTab::new(&app);
        let day = chrono::Local::now().date_naive();
        let top = |tab: &LogbookTab| tab.rows[tab.view[0]].message.clone();
        assert_eq!(top(&tab), "eins");
        app.log("Info", "zwei", "T");
        tab.refresh(&app, day);
        assert_eq!(top(&tab), "eins", "kurz nach dem Laden noch nicht");
        tab.loaded = std::time::Instant::now() - PAUSE;
        tab.refresh(&app, day);
        assert_eq!((top(&tab).as_str(), tab.added), ("zwei", 1));
        // Ohne neuen Eintrag wird nicht geladen
        tab.rows.clear();
        tab.loaded = std::time::Instant::now() - PAUSE;
        tab.refresh(&app, day);
        assert!(tab.rows.is_empty());
        // Halb getipptes Datum stört nicht, der nächste Tag kommt dazu
        tab.start = "1".into();
        app.log("Info", "drei", "T");
        let next = day.succ_opt().unwrap();
        tab.refresh(&app, next);
        assert_eq!((top(&tab).as_str(), tab.end.as_str()), ("drei", next.format("%d.%m.%Y").to_string().as_str()));
        tab.start = day.format("%d.%m.%Y").to_string();
        let old = day.pred_opt().unwrap();
        (tab.start, tab.end) = (old.format("%d.%m.%Y").to_string(), old.format("%d.%m.%Y").to_string());
        tab.load(&app);
        app.log("Info", "vier", "T");
        tab.loaded = std::time::Instant::now() - PAUSE;
        tab.refresh(&app, next);
        assert!(tab.rows.is_empty() && tab.end == old.format("%d.%m.%Y").to_string());
    }
}
