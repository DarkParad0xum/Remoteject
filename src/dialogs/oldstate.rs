//! Datei > Aus früherem Stand zurückholen: eine vom Server aufgehobene Fassung oder eine Sicherung
//! lesen, zeigen, was seitdem fehlt oder geändert ist, und Einträge daraus zurückholen
//! (`oldstate`). Nur für Administratoren.

use crate::app::{App, DialogView};
use crate::backup::TempFile;
use crate::dbfile::file::{keyfile_hash, Login};
use crate::fault::Fault;
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::oldstate::{compare, restore, Item, Key, Kind, OldState, Why};
use crate::server::client::OldVersion;
use crate::ui_util;
use egui::{vec2, RichText};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;

pub fn title() -> &'static str {
    t("Aus früherem Stand zurückholen", "Bring back from earlier state")
}

/// Bedienbar? Offene Datenbank, als Administrator angemeldet, nicht nur lesend.
pub fn may_open(app: &App) -> bool {
    app.db_ready() && app.is_admin() && !app.read_only()
}

pub fn open(app: &mut App) {
    if may_open(app) {
        let d = OldDlg::new(app);
        app.open_dialog(Box::new(d));
    }
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=oldstate`): die Demo gegen ihren Stand kurz davor verglichen,
/// `oldstatelist` die Liste der Fassungen eines Servers mit erfundenen Zeiten.
pub fn demo(app: &mut App, list: bool) {
    let mut d = OldDlg::new(app);
    if list {
        let at = |h: i64| chrono::Utc::now().timestamp() - h * 3600;
        d.versions = Versions::Known([2, 5, 27, 50, 170].iter().map(|h| OldVersion { id: h.to_string(), at: at(*h), size: 180_000 - *h as u64 * 300 }).collect());
    } else {
        let key = Key::Login(Login { password: crate::app::DEMO_PASSWORD.into(), ..Default::default() });
        let copy = crate::backup::temp_file("oldstate-demo");
        let ops = app.db.file().expect("Demo offen");
        let old = ops.vacuum_into(&copy.0).and_then(|_| OldState::load(&copy.0, &ops.me().username, &key));
        let ids: Vec<String> = app.conns.iter().filter(|c| !c.deleted).map(|c| c.id.clone()).collect();
        app.delete_node(&crate::app::Node::Conn(ids[0].clone()));
        if let Some(mut c) = app.conn(&ids[1]).cloned() {
            (c.name, c.target) = ("DC-ALT".into(), "192.0.2.99".into());
            app.save_conn(c);
        }
        d.label = t("Fassung vom 21.12.2026 17:40", "Version of 21.12.2026 17:40").into();
        d.loaded(app, old);
        if let Some(p) = d.picked.first_mut() {
            *p = true;
        }
    }
    app.open_dialog(Box::new(d));
}

enum Versions {
    /// Datenbankdatei: es gibt nur Sicherungen
    None,
    Loading(Receiver<Result<Option<Vec<OldVersion>>, Fault>>),
    Known(Vec<OldVersion>),
    /// Server zu alt oder gerade nicht erreichbar
    Failed(String),
}

/// Laufender Schritt im Hintergrund.
enum Work {
    Fetch(Receiver<Result<(), Fault>>),
    Load(Receiver<Result<OldState, Fault>>),
}

pub struct OldDlg {
    versions: Versions,
    /// Eigene Kopie des gewählten Stands, verschwindet mit dem Dialog
    file: Option<Arc<TempFile>>,
    /// Bezeichnung des gewählten Stands
    label: String,
    work: Option<Work>,
    /// Kennwort von damals; `Some`: das jetzige passt nicht
    password: Option<String>,
    focus: bool,
    old: Option<OldState>,
    items: Vec<Item>,
    picked: Vec<bool>,
    filter: String,
    error: Option<String>,
    info: Option<String>,
}

/// "22.12.2026 14:03" in Ortszeit.
fn when(at: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(at, 0).single().map(|d| d.format(&crate::i18n::date_time_format("%H:%M")).to_string()).unwrap_or_default()
}

fn kind_text(k: Kind) -> &'static str {
    match k {
        Kind::Folder => t("Ordner", "Folder"),
        Kind::Conn => t("Verbindung", "Connection"),
        Kind::Cred => t("Gruppenanmeldedaten", "Group credentials"),
        Kind::Profile => t("Gruppeneinstellungen", "Group settings"),
    }
}

fn why_text(w: &Why) -> String {
    match w {
        Why::Gone => t("fehlt", "missing").into(),
        Why::Trash => t("im Papierkorb", "in the recycle bin").into(),
        Why::Changed(f) => tf("geändert: {}", "changed: {}", &[&f.join(", ")]),
    }
}

impl OldDlg {
    fn new(app: &App) -> OldDlg {
        OldDlg {
            versions: app.db.remote().map_or(Versions::None, |r| Versions::Loading(r.versions(&app.ctx))),
            file: None,
            label: String::new(),
            work: None,
            password: None,
            focus: false,
            old: None,
            items: Vec::new(),
            picked: Vec::new(),
            filter: String::new(),
            error: None,
            info: None,
        }
    }

    /// Antworten aus dem Hintergrund übernehmen.
    fn update(&mut self, app: &mut App) {
        if let Versions::Loading(rx) = &self.versions {
            let gone = || t("Der Server antwortet nicht.", "The server does not respond.").to_string();
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                Ok(Ok(Some(v))) => self.versions = Versions::Known(v),
                Ok(Ok(None)) => self.versions = Versions::Failed(t("Der Server ist älter und gibt frühere Fassungen noch nicht heraus. Bitte erst den Server aktualisieren.", "The server is older and does not hand out earlier versions yet. Please update the server first.").into()),
                Ok(Err(e)) => self.versions = Versions::Failed(e.text),
                Err(TryRecvError::Disconnected) => self.versions = Versions::Failed(gone()),
            }
        }
        match &self.work {
            Some(Work::Fetch(rx)) => match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                Ok(Ok(())) => self.read(app),
                Ok(Err(e)) => self.fail(e.text),
                Err(TryRecvError::Disconnected) => self.fail(t("Der Server antwortet nicht.", "The server does not respond.").into()),
            },
            Some(Work::Load(rx)) => match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                Ok(r) => self.loaded(app, r),
                Err(TryRecvError::Disconnected) => self.fail(t("Der frühere Stand lässt sich nicht lesen.", "The earlier state cannot be read.").into()),
            },
            None => {}
        }
    }

    fn fail(&mut self, e: String) {
        self.work = None;
        self.file = None;
        self.password = None;
        self.error = Some(e);
    }

    fn fetch(&mut self, app: &App, v: &OldVersion) {
        let Some(r) = app.db.remote() else { return };
        let file = Arc::new(crate::backup::temp_file("oldstate"));
        self.label = tf("Stand bis {}", "State until {}", &[&when(v.at)]);
        self.work = Some(Work::Fetch(r.fetch_version(&app.ctx, &v.id, &file.0)));
        self.file = Some(file);
        (self.error, self.info, self.password) = (None, None, None);
    }

    fn pick_backup(&mut self, app: &App) {
        let Some(zip) = rfd::FileDialog::new().set_title(t("Sicherung wählen", "Choose backup")).add_filter("ZIP", &["zip"]).pick_file() else { return };
        (self.error, self.info, self.password) = (None, None, None);
        match crate::backup::extract_same(app, &zip) {
            Ok(f) => {
                self.label = tf("Sicherung {}", "Backup {}", &[&zip.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()]);
                self.file = Some(Arc::new(f));
                self.read(app);
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Liest die Kopie im Hintergrund, mit der jetzigen Anmeldung oder dem Kennwort von damals.
    fn read(&mut self, app: &App) {
        self.work = None;
        let (Some(file), Some(ops)) = (self.file.clone(), app.db.file()) else { return };
        let user = ops.me().username;
        let key = match (&self.password, &app.kek) {
            (Some(pw), _) => {
                let path = app.db_reg.list.get(app.db_reg.active).map(|e| e.keyfile.trim().to_string()).unwrap_or_default();
                let keyfile = if path.is_empty() { None } else { keyfile_hash(std::path::Path::new(&path)).ok() };
                Key::Login(Login { password: pw.clone(), keyfile, ..Default::default() })
            }
            (None, Some(k)) => Key::Kek(k.clone()),
            (None, None) => {
                self.password = Some(String::new());
                self.focus = true;
                return;
            }
        };
        self.error = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = app.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(OldState::load(&file.0, &user, &key));
            ctx.request_repaint();
        });
        self.work = Some(Work::Load(rx));
    }

    fn loaded(&mut self, app: &App, r: Result<OldState, Fault>) {
        self.work = None;
        match r {
            Ok(old) => {
                self.password = None;
                self.old = Some(old);
                self.file = None;
                self.compare(app);
            }
            Err(e) if e.kind == crate::fault::Kind::BadLogin => {
                if self.password.is_some() {
                    self.error = Some(e.text);
                }
                self.password.get_or_insert_default();
                self.focus = true;
            }
            Err(e) => self.fail(e.text),
        }
    }

    fn compare(&mut self, app: &App) {
        self.items = self.old.as_ref().map(|o| compare(app, o)).unwrap_or_default();
        self.picked = vec![false; self.items.len()];
    }

    fn bring_back(&mut self, app: &mut App) {
        let Some(old) = &self.old else { return };
        let picks: Vec<(Kind, String)> = self.items.iter().zip(&self.picked).filter(|x| *x.1).map(|(i, _)| (i.kind, i.id.clone())).collect();
        let names: Vec<&str> = self.items.iter().zip(&self.picked).filter(|x| *x.1).map(|(i, _)| i.name.as_str()).collect();
        match restore(app, old, &picks) {
            Ok(locked) => {
                app.log("Info", &format!("{} ({}): {}", t("Zurückgeholt", "Brought back"), self.label, names.join(", ")), "Remoteject.OldState");
                app.reload_all();
                let mut text = tf("Zurückgeholt: {}.", "Brought back: {}.", &[&names.len().to_string()]);
                if !locked.is_empty() {
                    text += &format!(" {}", tf("Wieder angelegt und vorerst nur für Administratoren sichtbar: {}. Freigaben unter \"Rechte am Ordner\" neu vergeben.", "Created again and for now only visible to administrators: {}. Share again under \"Folder permissions\".", &[&locked.join(", ")]));
                }
                (self.info, self.error) = (Some(text), None);
                self.compare(app);
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Schritt 1: welcher Stand?
    fn choose_ui(&mut self, ui: &mut egui::Ui, app: &App) {
        let pal = app.pal;
        ui.add(egui::Label::new(t(
            "Zeigt, was seit einem früheren Stand gelöscht oder geändert wurde, und holt einzelne Einträge daraus zurück. Alles andere bleibt, wie es ist.",
            "Shows what has been deleted or changed since an earlier state and brings back single entries from it. Everything else stays as it is.",
        )).wrap());
        ui.add_space(6.0);
        let busy = self.work.is_some();
        let mut pick: Option<OldVersion> = None;
        match &self.versions {
            Versions::None => {
                ui.add(egui::Label::new(RichText::new(t("Diese Datenbank ist eine Datei, frühere Stände stecken in ihren Sicherungen (Datei > Backup und die automatischen).", "This database is a file, earlier states are in its backups (File > Backup and the automatic ones).")).color(pal.text_weak)).wrap());
            }
            Versions::Loading(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(t("Frage den Server ...", "Asking the server ..."));
                });
            }
            Versions::Failed(e) => {
                ui.add(egui::Label::new(RichText::new(e.as_str()).color(pal.danger)).wrap());
            }
            Versions::Known(v) if v.is_empty() => {
                ui.label(RichText::new(t("Der Server hat noch keine frühere Fassung.", "The server has no earlier version yet.")).color(pal.text_weak));
            }
            Versions::Known(v) => {
                ui.label(RichText::new(t("Vom Server aufgehobene Stände, jeder galt bis zu dieser Zeit:", "States kept by the server, each was valid until this time:")).color(pal.label_blue));
                egui::Frame::new().fill(pal.grid_bg).stroke(egui::Stroke::new(1.0, pal.grid_line)).inner_margin(4).show(ui, |ui| {
                    egui::ScrollArea::vertical().id_salt("oldstate_versions").max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                        for x in v {
                            let text = format!("{}   ({} KB)", when(x.at), x.size.div_ceil(1024));
                            let r = ui.add_enabled(!busy, egui::Button::selectable(false, text).min_size(vec2(ui.available_width(), 20.0)));
                            if r.clicked() {
                                pick = Some(x.clone());
                            }
                        }
                    });
                });
            }
        }
        if let Some(v) = pick {
            self.fetch(app, &v);
        }
        if busy {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tf("Lese {} ...", "Reading {} ...", &[&self.label]));
            });
        }
        if let Some(pw) = self.password.as_mut().filter(|_| !busy) {
            ui.add_space(6.0);
            ui.add(egui::Label::new(tf("{}: Damals galt für dein Konto ein anderes Kennwort. Bitte das von damals eingeben.", "{}: Your account had a different password then. Please enter the one from that time.", &[&self.label])).wrap());
            let r = ui_util::password_edit(ui, pw, 260.0, true, None);
            if std::mem::take(&mut self.focus) {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let empty = pw.is_empty();
            let b = ui_util::why(ui_util::icon_button(ui, Glyph::Check, t("Öffnen", "Open"), !empty), ui_util::missing(&[(empty, t("Kennwort", "Password"))]).as_deref());
            if b.clicked() || (enter && !empty) {
                self.read(app);
            }
        }
    }

    /// Schritt 2: was davon?
    fn items_ui(&mut self, ui: &mut egui::Ui, app: &App) {
        let pal = app.pal;
        ui.label(RichText::new(&self.label).color(pal.label_blue));
        if self.items.is_empty() {
            ui.add_space(6.0);
            ui.label(t("Kein Unterschied zu jetzt, es gibt nichts zurückzuholen.", "No difference to now, there is nothing to bring back."));
            return;
        }
        ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text(t("Filtern", "Filter")).desired_width(f32::INFINITY));
        ui.add_space(4.0);
        let q = self.filter.trim().to_lowercase();
        let hit: Vec<usize> = (0..self.items.len()).filter(|i| { let x = &self.items[*i]; q.is_empty() || x.name.to_lowercase().contains(&q) || x.path.to_lowercase().contains(&q) }).collect();
        egui::Frame::new().fill(pal.grid_bg).stroke(egui::Stroke::new(1.0, pal.grid_line)).inner_margin(4).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("oldstate_items").max_height(300.0).min_scrolled_height(300.0).auto_shrink([false, false]).show_rows(ui, 38.0, hit.len(), |ui, range| {
                for &i in &hit[range] {
                    let x = &self.items[i];
                    ui.allocate_ui_with_layout(vec2(ui.available_width(), 38.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let name = if x.name.is_empty() { kind_text(x.kind).to_string() } else { x.name.clone() };
                        ui.checkbox(&mut self.picked[i], "").widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, false, format!("{name}, {}", why_text(&x.why))));
                        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
                        match x.kind {
                            Kind::Conn => {
                                let icon = self.old.as_ref().and_then(|o| o.conns.iter().find(|c| c.id == x.id)).map(|c| c.icon.clone()).unwrap_or_default();
                                icons::paint_icon_id(ui, r, &icon, &app.icon_tex, pal.dark);
                            }
                            k => icons::paint(ui.painter(), r, match k { Kind::Folder => Glyph::Folder, Kind::Cred => Glyph::Certificate, _ => Glyph::Monitor }, pal.dark),
                        }
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            let l = ui.add(egui::Label::new(name).truncate().sense(egui::Sense::click()));
                            let at = if x.path.is_empty() { kind_text(x.kind).to_string() } else { tf("{} in {}", "{} in {}", &[kind_text(x.kind), &x.path]) };
                            ui.add(egui::Label::new(RichText::new(format!("{at} · {}", why_text(&x.why))).small().color(pal.text_weak)).truncate());
                            if l.clicked() {
                                self.picked[i] = !self.picked[i];
                            }
                        });
                    });
                }
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            // Wirken auf das, was der Filter zeigt
            for (label, on) in [(t("Alle", "All"), true), (t("Keine", "None"), false)] {
                if ui.button(label).clicked() {
                    hit.iter().for_each(|i| self.picked[*i] = on);
                }
            }
            let n = self.picked.iter().filter(|p| **p).count();
            ui.label(RichText::new(tf("{} von {} ausgewählt", "{} of {} selected", &[&n.to_string(), &self.items.len().to_string()])).color(pal.text_weak));
        });
    }
}

impl DialogView for OldDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        self.update(app);
        let pal = app.pal;
        let (mut open, mut close, mut back, mut go, mut backup) = (true, false, false, false, false);
        let win = egui::Window::new(title())
            .id(egui::Id::unique("oldstate"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(560.0)
            .max_width(560.0);
        ui_util::titled(ctx, win, Glyph::Refresh, title(), Some(&mut open), |ui| {
            let step2 = self.old.is_some();
            if step2 {
                self.items_ui(ui, app);
            } else {
                self.choose_ui(ui, app);
            }
            for (text, color) in [(&self.info, pal.text), (&self.error, pal.danger)] {
                if let Some(text) = text {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(RichText::new(text.as_str()).color(color)).wrap());
                }
            }
            ui.add_space(8.0);
            ui.separator();
            ui_util::footer_row(ui, |ui| {
                close = ui_util::icon_button(ui, Glyph::Exit, t("Schließen", "Close"), true).clicked();
                if step2 {
                    back = ui_util::icon_button(ui, Glyph::ArrowUp, t("Anderer Stand", "Other state"), true).clicked();
                    let none = !self.picked.contains(&true);
                    let r = ui_util::icon_button(ui, Glyph::Check, t("Zurückholen", "Bring back"), !none);
                    go = ui_util::why(r, none.then(|| t("Erst ankreuzen, was zurück soll.", "First check what should come back."))).clicked();
                } else {
                    let busy = self.work.is_some();
                    let r = ui_util::icon_button(ui, Glyph::Open, t("Sicherung wählen ...", "Choose backup ..."), !busy);
                    backup = ui_util::why(r, busy.then(|| t("Der gewählte Stand wird gerade gelesen.", "The chosen state is being read."))).clicked();
                }
            });
        });
        if back {
            (self.old, self.error, self.info) = (None, None, None);
            self.filter.clear();
        }
        if go {
            self.bring_back(app);
        }
        if backup {
            self.pick_backup(app);
        }
        open && !close
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::demo_app;

    fn frame(d: &mut OldDlg, app: &mut App) {
        let ctx = app.ctx.clone();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 800.0))), ..Default::default() };
        ctx.run_ui(raw, |ui| assert!(d.show(ui.ctx(), app))).textures_delta.clear();
    }

    /// Eine Datei als frühere Fassung: vergleichen, ankreuzen, zurückholen, danach ist die Liste kürzer.
    #[test]
    fn pick_and_bring_back() {
        let (_g, mut app) = demo_app("oldstate-dialog", None);
        let id = app.conns.iter().find(|c| !c.deleted).unwrap().id.clone();
        let mut d = OldDlg::new(&app);
        let copy = crate::backup::temp_file("oldstate-dialog");
        app.db.file().unwrap().vacuum_into(&copy.0).unwrap();
        app.delete_node(&crate::app::Node::Conn(id.clone()));
        d.file = Some(Arc::new(copy));
        // Die Demo merkt sich keinen Kontoschlüssel
        d.read(&app);
        assert!(d.password.is_some() && d.work.is_none());
        d.password = Some(crate::app::DEMO_PASSWORD.into());
        d.read(&app);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while d.old.is_none() && std::time::Instant::now() < end {
            frame(&mut d, &mut app);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(d.items.iter().map(|i| (i.id.clone(), i.why.clone())).collect::<Vec<_>>(), [(id.clone(), Why::Trash)], "{:?}", d.error);
        d.picked[0] = true;
        d.bring_back(&mut app);
        frame(&mut d, &mut app);
        assert!(d.items.is_empty() && d.error.is_none() && d.info.is_some());
        assert!(!app.conn(&id).unwrap().deleted);
    }

    /// Passt die jetzige Anmeldung nicht zum Stand, fragt der Dialog nach dem Kennwort von damals.
    #[test]
    fn asks_for_the_old_password() {
        let (_g, mut app) = demo_app("oldstate-frage", None);
        let mut d = OldDlg::new(&app);
        d.loaded(&app, Err(crate::fault::Kind::BadLogin.into()));
        assert!(d.password.is_some() && d.error.is_none());
        frame(&mut d, &mut app);
        d.loaded(&app, Err(crate::fault::Kind::BadLogin.into()));
        assert!(d.error.is_some(), "auch das war falsch");
    }
}
