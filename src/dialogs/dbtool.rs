use crate::app::{App, DialogView};
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::ui_util;
use egui::{vec2, RichText};
use rusqlite::{Connection as Sql, OpenFlags};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Info,
    Error,
}

enum Msg {
    Line(Kind, String, String),
    Done { found: usize },
}

/// Optionen > Datenbank-Einstellungen > Wartung, "Datenbank prüfen": Protokoll (`verify_audit`) und Integrität der offenen Datei, nur lesend.
pub fn open(app: &mut App) {
    if app.db.file().is_none() {
        app.error(t("Datenbank prüfen", "Check database"), t("Keine Datenbank geöffnet.", "No database open."));
        return;
    }
    let mut dlg = DbToolDlg::new(app);
    dlg.start(app);
    app.open_dialog(Box::new(dlg));
}

struct DbToolDlg {
    /// Anzeige: Pfad oder Adresse auf dem Server
    location: String,
    /// Geprüfte Datei; bei einer Datenbank auf dem Server die lokale Kopie
    db_path: PathBuf,
    /// Datenbank auf dem Server, und ist er gerade nicht erreichbar?
    remote: Option<bool>,
    rows: Vec<(Kind, String, String)>,
    rx: Option<Receiver<Msg>>,
    selected: Option<usize>,
}

fn stamp() -> String {
    chrono::Local::now().format("%Y/%m/%d %H:%M:%S%.3f").to_string()
}

impl DbToolDlg {
    fn new(app: &App) -> Self {
        let location = app.db.location();
        let db_path = app.db.file().map(|f| f.path().to_path_buf()).unwrap_or_else(|| PathBuf::from(&location));
        DbToolDlg { location, db_path, remote: app.db.remote().map(|r| r.offline()), rows: Vec::new(), rx: None, selected: None }
    }

    fn start(&mut self, app: &mut App) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.rx = Some(rx);
        let path = self.db_path.clone();
        let (location, remote) = (self.location.clone(), self.remote);
        let ctx = app.ctx.clone();
        // Das Protokoll prüft die angemeldete Datei selbst (vertraute Schlüssel des Kontos), also
        // hier im UI-Thread; es liest nur und ist schnell. Den Rest übernimmt der Thread.
        let audit = match app.db.file() {
            Some(f) => f.verify_audit(),
            None => Err(t("Keine Datenbank geöffnet.", "No database open.").into()),
        };
        std::thread::spawn(move || {
            match Sql::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
                Ok(db) => {
                    let _ = db.busy_timeout(std::time::Duration::from_secs(15));
                    run_check(&db, &location, remote, audit, &tx, &ctx);
                }
                Err(e) => {
                    let _ = tx.send(Msg::Line(Kind::Error, stamp(), tf("Datenbank konnte nicht geöffnet werden: {}", "Database could not be opened: {}", &[&e.to_string()])));
                    let _ = tx.send(Msg::Done { found: 1 });
                }
            }
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, app: &mut App) {
        let Some(rx) = &self.rx else { return };
        let mut done = None;
        loop {
            match rx.try_recv() {
                Ok(Msg::Line(k, ts, s)) => self.rows.push((k, ts, s)),
                Ok(Msg::Done { found }) => done = Some(found),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // Ohne Ergebnis zu Ende: sonst liefe die Anzeige ewig weiter
                    if done.is_none() {
                        self.rows.push((Kind::Error, stamp(), t("Die Prüfung ist abgebrochen.", "The check was aborted.").into()));
                        done = Some(1);
                    }
                    break;
                }
            }
        }
        if let Some(found) = done {
            self.rx = None;
            app.log(
                if found > 0 { "Error" } else { "Info" },
                &tf("{} -> {} Fehler gefunden", "{} -> {} errors found", &[t("Datenbank geprüft", "Database checked"), &found.to_string()]),
                "Remoteject.DatabaseTool.Check",
            );
            let title = t("Datenbankprüfung beendet", "Database check finished");
            if found > 0 {
                app.error(title, &tf("Die Überprüfung der Datenbank ist abgeschlossen. Gefundene Fehler: {}", "The database check is complete. Errors found: {}", &[&found.to_string()]));
            } else {
                app.info(title, t("Die Überprüfung der Datenbank ist abgeschlossen, keine Fehler gefunden.", "The database check is complete, no errors found."));
            }
        }
    }
}

impl DialogView for DbToolDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        self.poll(app);
        let mut open = true;
        let dark = app.dark();
        let pal = app.pal;
        let running = self.rx.is_some();
        let mut check = false;
        ui_util::dialog_window(ctx, "dbtool_dlg", Glyph::Shield, t("Remoteject / Datenbanktool", "Remoteject / Database tool"), vec2(740.0, 590.0), &mut open, |ui| {
            // Geprüft wird immer die offene Datenbank, eine Auswahl gibt es nicht
            ui_util::caption(ui, t("Datenbank", "Database"));
            ui.add(egui::Label::new(self.location.as_str()).truncate());
            ui.add_space(6.0);
            let list_h = (ui.available_height() - 34.0).max(120.0);
            let stroke = ui.visuals().widgets.noninteractive.bg_stroke.color;
            egui::Frame::new().fill(pal.grid_bg).stroke(egui::Stroke::new(1.0, stroke)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(list_h);
                egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show_rows(ui, 22.0, self.rows.len(), |ui, range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let font = egui::TextStyle::Body.resolve(ui.style());
                    for i in range {
                        let (kind, ts, msg) = &self.rows[i];
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), egui::Sense::click());
                        let sel = self.selected == Some(i);
                        crate::ui_util::name_option(&resp, true, sel, &format!("{} {ts} {msg}", if matches!(kind, Kind::Error) { t("Fehler", "Error") } else { "Info" }));
                        let (bg, fg) = if sel { (pal.select, pal.select_text) } else { (pal.grid_bg, pal.text) };
                        let p = ui.painter();
                        p.rect_filled(rect, 0.0, bg);
                        let icon_r = egui::Rect::from_min_size(rect.min, vec2(24.0, 22.0));
                        let g = match kind {
                            Kind::Info => Glyph::Info,
                            Kind::Error => Glyph::Error,
                        };
                        icons::paint(p, egui::Rect::from_center_size(icon_r.center(), vec2(16.0, 16.0)), g, dark);
                        let ts_r = egui::Rect::from_min_size(egui::pos2(rect.left() + 24.0, rect.top()), vec2(160.0, 22.0));
                        for x in [icon_r.right(), ts_r.right()] {
                            p.line_segment([egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())], egui::Stroke::new(1.0, pal.grid_line));
                        }
                        p.line_segment([rect.left_bottom(), rect.right_bottom()], egui::Stroke::new(1.0, pal.grid_line));
                        p.text(egui::pos2(ts_r.left() + 4.0, rect.center().y), egui::Align2::LEFT_CENTER, ts, font.clone(), fg);
                        p.with_clip_rect(egui::Rect::from_min_max(egui::pos2(ts_r.right() + 1.0, rect.top()), rect.max))
                            .text(egui::pos2(ts_r.right() + 4.0, rect.center().y), egui::Align2::LEFT_CENTER, msg, font.clone(), fg);
                        if resp.clicked() {
                            self.selected = Some(i);
                        }
                        // Lange Meldungen sind abgeschnitten
                        resp.on_hover_text(msg).context_menu(|ui| {
                            if ui.button(t("Kopieren", "Copy")).clicked() {
                                ui.ctx().copy_text(format!("{ts}\t{msg}"));
                                ui.close();
                            }
                        });
                    }
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if running {
                    ui.spinner();
                    ui.label(RichText::new(t("Prüfung läuft ...", "Check running ...")).color(ui.visuals().weak_text_color()));
                }
                ui_util::footer_right(ui, |ui| {
                    if ui_util::icon_button(ui, Glyph::Database, t("Prüfen", "Check"), !running).clicked() {
                        check = true;
                    }
                    if ui_util::icon_button(ui, Glyph::Clear, t("Log leeren", "Clear log"), !running).clicked() {
                        self.rows.clear();
                        self.selected = None;
                    }
                });
            });
        });
        if check {
            self.rows.clear();
            self.selected = None;
            self.start(app);
        }
        if running {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        // Während der Prüfung nicht schließen, sonst läuft der Thread ohne Anzeige weiter
        open || running
    }
}

// ---- Prüfung im Hintergrund ----------------------------------------------------------

struct Ctx<'a> {
    tx: &'a Sender<Msg>,
    repaint: &'a egui::Context,
}

impl Ctx<'_> {
    fn line(&self, k: Kind, s: String) {
        let _ = self.tx.send(Msg::Line(k, stamp(), s));
        self.repaint.request_repaint();
    }
}

/// `audit`: Ergebnis von `verify_audit` (Zahl der Einträge oder der Fehler).
fn run_check(db: &Sql, location: &str, remote: Option<bool>, audit: Result<usize, crate::fault::Fault>, tx: &Sender<Msg>, repaint: &egui::Context) {
    let c = Ctx { tx, repaint };
    let mut found = 0usize;
    c.line(Kind::Info, tf("Datenbank: '{}'", "Database: '{}'", &[location]));
    match remote {
        Some(false) => c.line(Kind::Info, t("Geprüft wird die lokale Kopie, sie ist mit dem Server abgeglichen.", "The local copy is checked, it is synchronized with the server.").to_string()),
        Some(true) => c.line(Kind::Info, t("Der Server ist nicht erreichbar. Geprüft wird die lokale Kopie mit dem letzten bekannten Stand.", "The server cannot be reached. The local copy with the last known state is checked.").to_string()),
        None => {}
    }
    c.line(Kind::Info, t("Prüfe Protokoll (Verkettung, Hashes, Signaturen)", "Checking changelog (chain, hashes, signatures)").to_string());
    match audit {
        Ok(n) => c.line(Kind::Info, tf("Protokoll: {} Einträge geprüft, ok", "Changelog: {} entries checked, ok", &[&n.to_string()])),
        Err(e) => {
            c.line(Kind::Error, format!("{}: {e}", t("Protokoll", "Changelog")));
            found += 1;
        }
    }
    c.line(Kind::Info, t("Prüfe Integrität (PRAGMA integrity_check)", "Checking integrity (PRAGMA integrity_check)").to_string());
    // Auch ein Fehler beim Lesen selbst (etwa eine gesperrte Datei) ist ein Befund mit Text
    let res: Vec<String> = db.prepare("PRAGMA integrity_check").and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0))?.collect()).unwrap_or_else(|e| vec![e.to_string()]);
    if res.len() == 1 && res[0].eq_ignore_ascii_case("ok") {
        c.line(Kind::Info, t("Integritätsprüfung: ok", "Integrity check: ok").to_string());
    } else {
        for r in res.iter().take(100) {
            c.line(Kind::Error, format!("{}: {}", t("Integritätsprüfung", "Integrity check"), r));
        }
        found += res.len().max(1);
    }
    c.line(Kind::Info, tf("Prüfung beendet. {} Fehler gefunden.", "Check finished. {} errors found.", &[&found.to_string()]));
    let _ = tx.send(Msg::Done { found });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Prüfung der offenen Datenbank bis zum Ende: Zahl der Befunde und die Zeilen.
    pub(crate) fn run(app: &mut App) -> (usize, Vec<(Kind, String, String)>) {
        let mut dlg = DbToolDlg::new(app);
        dlg.start(app);
        let rx = dlg.rx.take().expect("Prüfung läuft");
        let mut rows = Vec::new();
        loop {
            match rx.recv_timeout(std::time::Duration::from_secs(30)).expect("Prüfung endet") {
                Msg::Line(k, ts, s) => rows.push((k, ts, s)),
                Msg::Done { found } => return (found, rows),
            }
        }
    }

    /// Frische Datei: kein Befund, die Zahl der geprüften Protokolleinträge steht da. Nach einer
    /// geänderten Signatur im Protokoll: ein Befund.
    #[test]
    fn check_reports_audit() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-dbtool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let n = app.db.file().expect("Datei offen").verify_audit().expect("Protokoll in Ordnung");
        let (found, rows) = run(&mut app);
        assert_eq!(found, 0, "{rows:?}");
        assert!(rows.iter().any(|(k, _, s)| *k == Kind::Info && s.contains(&n.to_string()) && s.contains(t("Protokoll", "Changelog"))), "{rows:?}");
        rusqlite::Connection::open(dir.join(crate::testutil::FILE))
            .unwrap()
            .execute("UPDATE audit SET sig = zeroblob(64) WHERE seq = (SELECT MIN(seq) FROM audit)", [])
            .unwrap();
        let (found, rows) = run(&mut app);
        assert_eq!(found, 1, "{rows:?}");
        assert!(rows.iter().any(|(k, _, s)| *k == Kind::Error && s.contains(t("Protokoll", "Changelog"))), "{rows:?}");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
