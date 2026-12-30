//! Serverlog (Anzeigen > Serverlog): letzte Verbindung, Dauer und Benutzer je Verbindung.

use super::logbook::{columns, fmt_stamp, head_cell, icon_cell, sort_view, table, text_cell};
use crate::app::{App, TabView};
use crate::i18n::{t, tk};
use crate::icons::Glyph;
use crate::model::Protocol;
use crate::ui_util;
use crate::wts::fmt_duration;
use egui::Stroke;
use std::cell::Cell;
use std::rc::Rc;

struct Row {
    id: String,
    protocol: Protocol,
    kind: String,
    name: String,
    target: String,
    /// Rohwert für die Sortierung
    last_raw: String,
    last: String,
    last_dur: i64,
    total: i64,
    user: String,
}

/// Foto (REMOTEJECT_DIALOG=serverlog): mit Nutzungsdaten, eine Verbindung mit eigenem Symbol. Schreibt in
/// die Datenbank, deshalb nur in der Demo (`App::demo`).
pub fn demo(app: &mut App) {
    if app.demo.is_none() {
        return;
    }
    let list: Vec<_> = app.conns.iter().filter(|c| !c.deleted).cloned().collect();
    for (i, mut c) in list.into_iter().enumerate() {
        c.last_connection = Some(format!("2026-12-15 1{}:20:00.0000000", i % 10));
        c.last_con_time = 340;
        c.con_time = 5400;
        c.last_user = "administrator".into();
        if i == 0 {
            c.icon = crate::icons::ICON_WEB.into();
        }
        app.save_conn(c);
    }
    let v = ServerlogTab::new(app);
    app.open_tab(Box::new(v));
}

pub struct ServerlogTab {
    rows: Vec<Row>,
    view: Vec<usize>,
    sort_col: Option<usize>,
    sort_asc: bool,
    selected: Option<String>,
    reload: Rc<Cell<bool>>,
}

impl ServerlogTab {
    pub fn new(app: &App) -> Self {
        let mut s = Self { rows: Vec::new(), view: Vec::new(), sort_col: Some(3), sort_asc: false, selected: None, reload: Rc::new(Cell::new(false)) };
        s.load(app);
        s
    }

    fn load(&mut self, app: &App) {
        self.rows = app
            .conns
            .iter()
            .filter(|c| !c.deleted && c.last_connection.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false))
            .map(|c| {
                let raw = c.last_connection.clone().unwrap_or_default();
                Row {
                    id: c.id.clone(),
                    protocol: c.protocol,
                    kind: tk(c.protocol.label_key()).to_string(),
                    name: c.name.clone(),
                    target: c.target.clone(),
                    last: fmt_stamp(&raw),
                    last_raw: raw,
                    last_dur: c.last_con_time,
                    total: c.con_time,
                    user: c.last_user.clone(),
                }
            })
            .collect();
        self.view = (0..self.rows.len()).collect();
        self.apply_sort();
    }

    fn apply_sort(&mut self) {
        let asc = self.sort_asc;
        let num = |v: i64| format!("{v:020}");
        match self.sort_col {
            Some(0) => sort_view(&self.rows, &mut self.view, asc, |r| r.kind.clone()),
            Some(1) => sort_view(&self.rows, &mut self.view, asc, |r| r.name.clone()),
            Some(2) => sort_view(&self.rows, &mut self.view, asc, |r| r.target.clone()),
            Some(3) => sort_view(&self.rows, &mut self.view, asc, |r| r.last_raw.clone()),
            Some(4) => sort_view(&self.rows, &mut self.view, asc, |r| num(r.last_dur)),
            Some(5) => sort_view(&self.rows, &mut self.view, asc, |r| num(r.total)),
            Some(6) => sort_view(&self.rows, &mut self.view, asc, |r| r.user.clone()),
            _ => {}
        }
    }
}

impl TabView for ServerlogTab {
    fn title(&self) -> String {
        t("Serverlog", "Server log").to_string()
    }
    fn glyph(&self) -> Glyph {
        Glyph::Chart
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        if self.reload.replace(false) {
            self.load(app);
        }
        let pal = app.pal;
        let dark = app.dark();
        egui::Panel::bottom("serverlog_footer").frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 6, bottom: 0 })).show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui_util::icon_button_w(ui, Glyph::Clear, t("Zurücksetzen", "Reset"), true, 100.0).clicked() {
                    let flag = self.reload.clone();
                    app.ask(
                        t("Serverlog", "Server log"),
                        t("Sollen die Verbindungsdaten aller Verbindungen zurückgesetzt werden?", "Reset the connection data of all connections?"),
                        Box::new(move |app: &mut App| {
                            let list: Vec<_> = app.conns.iter().filter(|c| c.last_connection.is_some() || c.con_time != 0 || c.last_con_time != 0 || !c.last_user.is_empty()).cloned().collect();
                            for mut c in list {
                                c.last_connection = None;
                                c.last_con_time = 0;
                                c.con_time = 0;
                                c.last_user.clear();
                                app.save_conn(c);
                            }
                            app.log("Info", t("Serverlog zurückgesetzt", "Server log reset"), "Remoteject.Reset");
                            flag.set(true);
                        }),
                    );
                }
                if ui_util::icon_button_w(ui, Glyph::Refresh, t("Aktualisieren", "Refresh"), true, 100.0).clicked() {
                    self.load(app);
                }
            });
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let h = ui.available_height() - 26.0;
            let cols = columns(ui.available_width(), &[1.1, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]);
            let heads = [
                t("Verbindungsart", "Connection type"),
                t("Name", "Name"),
                t("Ziel", "Target"),
                t("Letzte Verbindung", "Last connection"),
                t("Letzte Verbindungsdauer", "Last connection time"),
                t("Gesamtverbindungsdauer", "Total connection time"),
                t("Letzter Benutzer", "Last user"),
            ];
            let mut clicked_head: Option<usize> = None;
            let mut clicked_row: Option<(String, bool)> = None;
            egui::Frame::new().fill(pal.grid_bg).stroke(Stroke::new(1.0, pal.grid_line)).show(ui, |ui| {
                table(ui, "serverlog_table", cols, h)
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
                        body.rows(22.0, self.view.len(), |mut row| {
                            let r = &self.rows[self.view[row.index()]];
                            row.set_selected(self.selected.as_deref() == Some(r.id.as_str()));
                            // Symbol der Verbindung wie im Baum, auch ein eigenes
                            row.col(|ui| icon_cell(ui, &app.conn_icon(&r.id, r.protocol), &app.icon_tex, dark, &r.kind));
                            row.col(|ui| text_cell(ui, &r.name));
                            row.col(|ui| text_cell(ui, &r.target));
                            row.col(|ui| text_cell(ui, &r.last));
                            row.col(|ui| text_cell(ui, &fmt_duration(r.last_dur, false)));
                            row.col(|ui| text_cell(ui, &fmt_duration(r.total, false)));
                            row.col(|ui| text_cell(ui, &r.user));
                            let resp = row.response();
                            if resp.clicked() || resp.double_clicked() {
                                clicked_row = Some((r.id.clone(), resp.double_clicked()));
                            }
                        });
                    });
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
            if let Some((id, dbl)) = clicked_row {
                if dbl {
                    app.connect(&id, None);
                }
                self.selected = Some(id);
            }
        });
    }
}
