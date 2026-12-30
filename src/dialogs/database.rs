//! Mehrere Datenbanken im Menü Datei: Anlegen, Öffnen, zuletzt verwendet, Liste und aus
//! der Liste nehmen. Die Arbeit selbst steckt in `App` (create_db, open_db_file, switch_db ...).

use crate::app::{App, DialogView, NewDb};
use crate::i18n::t;
use crate::icons::Glyph;
use egui::{vec2, Ui};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

/// Woher die Schlüsseldatei einer neuen Datenbank kommt.
#[derive(Clone, Copy, PartialEq)]
enum KeySource {
    None,
    Existing,
    New,
}

/// Neue Datenbank: Name, Speicherort, eigenes Konto (wird Admin), Kennwort, Schlüsseldatei.
pub struct NewDbDlg {
    name: String,
    path: String,
    /// Speicherort von Hand gewählt: folgt nicht mehr dem Namen
    path_chosen: bool,
    user: String,
    display: String,
    pw1: String,
    pw2: String,
    key: KeySource,
    keyfile: String,
    /// "Auf diesem PC merken", vorbelegt
    remember: bool,
    error: Option<String>,
    focus: bool,
    /// Nach "Ersetzen? Ja" angelegt: Dialog schließen
    done: Rc<Cell<bool>>,
}

impl NewDbDlg {
    pub fn new() -> Self {
        // Windows-Benutzer ohne Domäne, wie er sich auch anmeldet
        let user = crate::winutil::current_user().rsplit('\\').next().unwrap_or_default().to_lowercase();
        let mut d = NewDbDlg {
            name: String::new(),
            path: String::new(),
            path_chosen: false,
            user,
            display: String::new(),
            pw1: String::new(),
            pw2: String::new(),
            key: KeySource::None,
            keyfile: String::new(),
            remember: true,
            error: None,
            focus: true,
            done: Rc::new(Cell::new(false)),
        };
        d.suggest_path();
        d
    }

    /// Vorschlag `<Datenordner>\<Name>.rdpdb` (ohne Namen `Datenbank.rdpdb`), solange der Pfad
    /// nicht von Hand geändert oder über "Durchsuchen..." gewählt ist. Gibt es die Datei schon,
    /// eine freie mit Zähler (`dbreg::new_file_for`): ersetzt wird nur, was der Benutzer selbst wählt.
    fn suggest_path(&mut self) {
        if self.path_chosen {
            return;
        }
        self.path = crate::dbreg::new_file_for(&self.name, &crate::winutil::data_dir()).display().to_string();
    }

    fn request(&self) -> Result<NewDb, String> {
        if self.pw1 != self.pw2 {
            return Err(t("Die Kennwörter stimmen nicht überein.", "The passwords do not match.").into());
        }
        crate::dbfile::accounts::check_password_len(&self.pw1)?;
        if self.path.trim().is_empty() {
            return Err(t("Bitte einen Speicherort wählen.", "Please choose a location.").into());
        }
        if self.key != KeySource::None && self.keyfile.trim().is_empty() {
            return Err(t("Bitte die Schlüsseldatei wählen.", "Please choose the key file.").into());
        }
        Ok(NewDb {
            name: self.name.trim().into(),
            path: PathBuf::from(self.path.trim()),
            user: self.user.trim().into(),
            display: self.display.trim().into(),
            password: self.pw1.clone(),
            keyfile: if self.key == KeySource::None { None } else { Some(PathBuf::from(self.keyfile.trim())) },
            create_keyfile: self.key == KeySource::New,
            overwrite: false,
            remember: self.remember,
        })
    }

    /// Anlegen; gibt es die selbst gewählte Datei schon, erst nach Rückfrage ersetzen. Ein
    /// Vorschlag wird vorher erneuert, falls die Datei inzwischen entstanden ist. `true` = Dialog
    /// schließen.
    fn submit(&mut self, app: &mut App) -> bool {
        self.suggest_path();
        let mut req = match self.request() {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e);
                return false;
            }
        };
        if req.path.exists() {
            let done = self.done.clone();
            let text = format!("{}\n{}\n\n{}", t("Die Datei gibt es schon:", "The file already exists:"), req.path.display(), t("Ersetzen? Alle Daten darin gehen verloren.", "Replace it? All data in it will be lost."));
            req.overwrite = true;
            app.ask(
                t("Datei ersetzen", "Replace file"),
                &text,
                Box::new(move |app: &mut App| match app.create_db(&req) {
                    Ok(()) => done.set(true),
                    Err(e) => app.error(t("Neue Datenbank", "New database"), &e),
                }),
            );
            return false;
        }
        match app.create_db(&req) {
            Ok(()) => true,
            Err(e) => {
                self.error = Some(e);
                false
            }
        }
    }
}

/// Hinweis zu "Auf diesem PC merken" bei einem Konto mit Schlüsseldatei (Anlegen-Dialog und
/// Menü Sicherheit).
pub fn keyfile_remember_hint() -> &'static str {
    t("An diesem PC wird die Schlüsseldatei dann nicht mehr gebraucht.", "On this PC the key file will then no longer be needed.")
}

/// Dauerhafter Hinweis im Anlegen-Dialog.
fn no_recovery_hint() -> &'static str {
    t(
        "Ohne Kennwort (und Schlüsseldatei, falls gewählt) kommt niemand mehr an die Daten. Es gibt keine Wiederherstellung.",
        "Without the password (and key file, if chosen) nobody can get at the data. There is no recovery.",
    )
}

impl DialogView for NewDbDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.done.get() {
            return false;
        }
        let mut keep = true;
        let mut open = true;
        let mut ok = false;
        let title = t("Neue Datenbank", "New database");
        crate::ui_util::titled(
            ctx,
            egui::Window::new(title).id(egui::Id::unique("newdbdlg")).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(460.0),
            Glyph::Database,
            title,
            Some(&mut open),
            |ui| {
                let w = 440.0;
                // Enter in einem Eingabefeld löst den Hauptknopf aus, wenn er bereit ist
                let enter_key = ui.input(|i| i.key_pressed(egui::Key::Enter));
                let mut enter = false;
                ui.label(t("Name der Datenbank:", "Name of the database:"));
                let r = ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(w));
                if std::mem::take(&mut self.focus) {
                    r.request_focus();
                }
                enter |= r.lost_focus();
                if r.changed() {
                    self.suggest_path();
                }
                ui.add_space(4.0);
                ui.label(t("Speicherort:", "Location:"));
                ui.horizontal(|ui| {
                    if ui.add(egui::TextEdit::singleline(&mut self.path).desired_width(w - 110.0)).changed() {
                        self.path_chosen = true;
                    }
                    if ui.add(egui::Button::new(t("Durchsuchen...", "Browse...")).min_size(vec2(102.0, 20.0))).clicked() {
                        let start = PathBuf::from(self.path.trim());
                        let dir = start.parent().filter(|d| d.is_dir()).map(PathBuf::from).unwrap_or_else(crate::winutil::data_dir);
                        let file = start.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| format!("{}.{}", crate::dbreg::safe_stem(&self.name), crate::dbfile::file::EXT));
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title(t("Datenbank speichern unter", "Save database as"))
                            .add_filter(t("Remoteject-Datenbank (*.rdpdb)", "Remoteject database (*.rdpdb)"), &[crate::dbfile::file::EXT])
                            .set_directory(dir)
                            .set_file_name(file)
                            .save_file()
                        {
                            self.path = p.display().to_string();
                            self.path_chosen = true;
                        }
                    }
                });
                ui.add_space(8.0);
                ui.label(egui::RichText::new(t("Eigenes Konto (wird Administrator)", "Own account (becomes administrator)")).strong());
                egui::Grid::new("newdb_grid").num_columns(2).spacing(vec2(8.0, 4.0)).show(ui, |ui| {
                    ui.label(t("Kontoname", "Account name"));
                    enter |= ui.add(egui::TextEdit::singleline(&mut self.user).desired_width(300.0)).lost_focus();
                    ui.end_row();
                    ui.label(t("Anzeigename", "Display name"));
                    enter |= ui.add(egui::TextEdit::singleline(&mut self.display).desired_width(300.0)).lost_focus();
                    ui.end_row();
                    ui.label(t("Kennwort", "Password"));
                    enter |= crate::ui_util::password_edit(ui, &mut self.pw1, 300.0, true, None).lost_focus();
                    ui.end_row();
                    ui.label(t("Wiederholung", "Repeat"));
                    enter |= crate::ui_util::password_edit(ui, &mut self.pw2, 300.0, true, None).lost_focus();
                    ui.end_row();
                });
                if !self.pw2.is_empty() && self.pw1 != self.pw2 {
                    ui.colored_label(app.pal.danger, t("Die Kennwörter stimmen nicht überein.", "The passwords do not match."));
                }
                ui.add_space(8.0);
                ui.label(egui::RichText::new(t("Schlüsseldatei", "Key file")).strong());
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.key, KeySource::None, t("keine", "none"));
                    ui.radio_value(&mut self.key, KeySource::Existing, t("vorhandene wählen", "choose existing"));
                    ui.radio_value(&mut self.key, KeySource::New, t("neue erzeugen", "create new"));
                });
                if self.key != KeySource::None {
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.keyfile).desired_width(w - 110.0));
                        if ui.add(egui::Button::new(t("Durchsuchen...", "Browse...")).min_size(vec2(102.0, 20.0))).clicked() {
                            let dlg = rfd::FileDialog::new().set_title(t("Schlüsseldatei", "Key file"));
                            let picked = if self.key == KeySource::New {
                                dlg.add_filter(t("Schlüsseldatei (*.key)", "Key file (*.key)"), &["key"]).set_file_name(format!("{}.key", crate::dbreg::safe_stem(&self.user))).save_file()
                            } else {
                                dlg.pick_file()
                            };
                            if let Some(p) = picked {
                                self.keyfile = p.display().to_string();
                            }
                        }
                    });
                    if self.key == KeySource::New {
                        ui.label(egui::RichText::new(t("Die Schlüsseldatei gut aufbewahren: ohne sie ist keine Anmeldung möglich.", "Keep the key file safe: signing in is not possible without it.")).color(ui.visuals().weak_text_color()));
                    }
                }
                ui.add_space(8.0);
                ui.checkbox(&mut self.remember, t("Auf diesem PC merken", "Remember on this PC"));
                if self.remember && self.key != KeySource::None {
                    ui.label(egui::RichText::new(keyfile_remember_hint()).color(ui.visuals().weak_text_color()));
                }
                // Immer sichtbar, nicht erst bei einem Fehler
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
                    crate::icons::paint(ui.painter(), r, Glyph::Warning, app.pal.dark);
                    ui.add(egui::Label::new(egui::RichText::new(no_recovery_hint()).color(app.pal.danger)).wrap());
                });
                if let Some(e) = &self.error {
                    ui.add_space(4.0);
                    ui.colored_label(app.pal.danger, e.as_str());
                }
                ui.add_space(6.0);
                let open = crate::ui_util::missing(&[
                    (self.name.trim().is_empty(), t("Name der Datenbank", "Name of the database")),
                    (self.user.trim().is_empty(), t("Kontoname", "Account name")),
                    (self.pw1.is_empty(), t("Kennwort", "Password")),
                ]);
                crate::ui_util::missing_line(ui, open.as_deref());
                ui.separator();
                crate::ui_util::footer_row(ui, |ui| {
                    let ready = open.is_none();
                    let (o, c) = crate::ui_util::main_or_why(ui, t("Anlegen", "Create"), open.as_deref(), t("Abbrechen", "Cancel"));
                    if c.clicked() {
                        keep = false;
                    }
                    if o.clicked() || (ready && enter && enter_key) {
                        ok = true;
                    }
                });
            },
        );
        if ok {
            if self.submit(app) {
                keep = false;
            }
        }
        keep && open
    }
}

/// Neue Datenbank anlegen.
pub fn new_database(app: &mut App) {
    app.open_dialog(Box::new(NewDbDlg::new()));
}

/// Vorhandene Datenbankdatei auswählen und öffnen.
pub fn open_database(app: &mut App) {
    let Some(file) = rfd::FileDialog::new()
        .set_title(t("Datenbank öffnen", "Open database"))
        .add_filter(t("Remoteject-Datenbank (*.rdpdb)", "Remoteject database (*.rdpdb)"), &[crate::dbfile::file::EXT])
        .set_directory(crate::winutil::data_dir())
        .pick_file()
    else {
        return;
    };
    if let Err(e) = app.open_db_file(&file) {
        app.error(t("Datenbank öffnen", "Open database"), &e);
    }
}

/// Wie viele Datenbanken "Zuletzt verwendet" zeigt.
pub const RECENT: usize = 5;

/// Anzeigename und Pfad von Eintrag `i` der Liste, bei einer Datenbank auf dem Server ihre Adresse.
pub fn entry_info(app: &App, i: usize) -> (String, String) {
    let Some(e) = app.db_reg.list.get(i) else { return (String::new(), String::new()) };
    if e.is_server() {
        let name = if e.name.is_empty() { e.url.rsplit('/').next().unwrap_or_default().to_string() } else { e.name.clone() };
        return (name, e.url.clone());
    }
    let path = e.file(&crate::winutil::data_dir()).display().to_string();
    let name = if e.name.is_empty() { crate::dbreg::default_name(std::path::Path::new(&path)) } else { e.name.clone() };
    (name, path)
}

/// Auf Eintrag `i` umschalten, Fehler als Meldung.
pub fn switch_to(app: &mut App, i: usize) {
    if let Err(e) = app.switch_db(i) {
        app.error(t("Datenbank wechseln", "Switch database"), &e);
    }
}

/// Einträge, die sich aus der Liste nehmen lassen (ohne offene Datenbank alle).
pub fn removable(app: &App) -> Vec<usize> {
    (0..app.db_reg.list.len()).filter(|&i| app.db_reg.removable(i)).collect()
}

/// Untermenü mit Datenbanken: Haken bei der aktiven, Pfad als Tooltip.
/// Ein Klick schaltet um (die aktive bleibt).
fn db_rows(app: &mut App, ui: &mut Ui, items: &[usize]) {
    let d = app.dark();
    let active = if app.no_db() { None } else { Some(app.db_reg.active) };
    for &i in items {
        let (name, path) = entry_info(app, i);
        if db_item(ui, &name, Some(i) == active, d).on_hover_text(path.as_str()).clicked() {
            ui.close();
            if Some(i) != active {
                switch_to(app, i);
            }
        }
    }
}

/// Datei > Zuletzt verwendet: die letzten benutzten, ohne die aktive, neueste oben.
pub fn recent_menu(app: &mut App, ui: &mut Ui) {
    let items = app.db_reg.recent(RECENT);
    db_rows(app, ui, &items);
}

/// Datei > Datenbankliste: alle bekannten Datenbanken.
pub fn list_menu(app: &mut App, ui: &mut Ui) {
    let items: Vec<usize> = (0..app.db_reg.list.len()).collect();
    db_rows(app, ui, &items);
}

/// Datei > Aus Liste entfernen: die Datei bleibt liegen.
pub fn remove_menu(app: &mut App, ui: &mut Ui) {
    let d = app.dark();
    for i in removable(app) {
        let (name, path) = entry_info(app, i);
        if db_item(ui, &name, false, d).on_hover_text(format!("{path}\n{}", t("Die Datei bleibt erhalten.", "The file is kept."))).clicked() {
            app.forget_db(i);
            ui.close();
            // Die übrigen Nummern gelten nicht mehr
            break;
        }
    }
}

/// Namen der Datenbanken in einem Untermenü, für Screenreader bei geschlossenem Menü.
pub fn names(app: &App, items: &[usize]) -> Vec<String> {
    items.iter().map(|&i| entry_info(app, i).0).collect()
}

/// Zeile einer Datenbank im Menü: Haken links bei der aktiven.
pub fn db_item(ui: &mut Ui, name: &str, active: bool, dark: bool) -> egui::Response {
    use egui::{pos2, Align2, Rect, Sense, Stroke, StrokeKind};
    let font = egui::TextStyle::Button.resolve(ui.style());
    let tw = ui.painter().layout_no_wrap(name.to_string(), font.clone(), egui::Color32::BLACK).size().x;
    let w = crate::mainui::menu_row_width(ui, tw + 70.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, active, name));
    if resp.hovered() {
        ui.painter().rect(rect, 0.0, ui.visuals().widgets.hovered.weak_bg_fill, Stroke::new(1.0, ui.visuals().selection.bg_fill.gamma_multiply(0.6)), StrokeKind::Inside);
    }
    if active {
        crate::icons::paint(ui.painter(), Rect::from_min_size(rect.min + vec2(4.0, 3.0), vec2(16.0, 16.0)), Glyph::Check, dark);
    }
    ui.painter().text(pos2(rect.left() + 34.0, rect.center().y), Align2::LEFT_CENTER, name, font, ui.visuals().text_color());
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Der Anlegen-Dialog schlägt den Windows-Benutzer ohne Domäne als Kontonamen vor und merkt
    /// sich die Datei vorbelegt.
    #[test]
    fn new_db_dialog_defaults() {
        let d = NewDbDlg::new();
        assert!(!d.user.contains('\\'), "ohne Domäne: {}", d.user);
        assert_eq!(d.user, std::env::var("USERNAME").unwrap_or_default().to_lowercase());
        assert!(d.remember);
        assert_eq!(crate::dbreg::safe_stem("..."), "Datenbank");
    }

    /// Name einer vorhandenen Datenbank: vorgeschlagen wird eine freie Datei mit Zähler, nie die
    /// vorhandene. Entsteht die vorgeschlagene inzwischen, nimmt das Anlegen die nächste freie,
    /// ohne "Ersetzen?" (das kommt nur bei einem selbst gewählten Pfad).
    #[test]
    fn suggestion_is_free_file() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-newdb-frei-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        std::fs::write(dir.join("Kunde.rdpdb"), b"x").unwrap();
        let mut dlg = NewDbDlg::new();
        dlg.name = "Kunde".into();
        dlg.suggest_path();
        assert_eq!(PathBuf::from(&dlg.path), dir.join("Kunde (2).rdpdb"));
        std::fs::write(dir.join("Kunde (2).rdpdb"), b"x").unwrap();
        (dlg.user, dlg.pw1, dlg.pw2) = ("admin".into(), "pw-test-1".into(), "pw-test-1".into());
        assert!(dlg.submit(&mut app), "angelegt: {:?}", dlg.error);
        assert!(app.new_dialogs.is_empty() && app.dialogs.is_empty(), "keine Rückfrage");
        assert!(dir.join("Kunde (3).rdpdb").is_file());
        assert_eq!(std::fs::read(dir.join("Kunde (2).rdpdb")).unwrap(), b"x", "vorhandene unberührt");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Kürzer als acht Zeichen legt nichts an, auch nicht am Dialog vorbei.
    #[test]
    fn short_password_is_refused() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-newdb-kurz-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let mut dlg = NewDbDlg::new();
        dlg.name = "Kurz".into();
        (dlg.user, dlg.pw1, dlg.pw2) = ("admin".into(), "1234567".into(), "1234567".into());
        assert!(!dlg.submit(&mut app) && dlg.error.is_some());
        let mut req = NewDbDlg { pw1: "12345678".into(), pw2: "12345678".into(), ..dlg }.request().unwrap();
        req.password = "1234567".into();
        assert!(app.create_db(&req).is_err());
        assert!(!req.path.exists(), "keine Datei übrig");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ein Bild nur mit dem Dialog; liefert die Werte der Textfelder mit ihrem Mittelpunkt.
    fn pass(app: &mut App, dlg: &mut NewDbDlg, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            dlg.show(ui.ctx(), app);
        });
        out.textures_delta.clear();
        let Some(upd) = out.platform_output.accesskit_update else { return Vec::new() };
        upd.nodes
            .iter()
            .filter_map(|(_, n)| {
                let b = n.bounds().filter(|b| b.x1 - b.x0 > 1.0)?;
                Some((n.value()?.to_string(), egui::pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32)))
            })
            .collect()
    }

    fn click(app: &mut App, dlg: &mut NewDbDlg, p: egui::Pos2) {
        let button = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        pass(app, dlg, vec![egui::Event::PointerMoved(p)]);
        pass(app, dlg, vec![button(true)]);
        pass(app, dlg, vec![button(false)]);
    }

    fn field(fields: &[(String, egui::Pos2)], value: &str) -> egui::Pos2 {
        fields.iter().find(|(v, _)| v == value).map(|(_, p)| *p).unwrap_or_else(|| panic!("Feld mit {value:?} in {fields:?}"))
    }

    /// Speicherort: von Anfang an `<Datenordner>\<Name>.rdpdb`, folgt dem eingetippten Namen, bis
    /// der Pfad von Hand geändert wird; danach lässt ein neuer Name ihn stehen.
    #[test]
    fn location_follows_name_until_edited() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-newdb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let data = crate::winutil::data_dir();
        let mut dlg = NewDbDlg::new();
        assert_eq!(PathBuf::from(&dlg.path), data.join("Datenbank.rdpdb"), "vorbelegt");
        for _ in 0..2 {
            pass(&mut app, &mut dlg, Vec::new());
        }
        pass(&mut app, &mut dlg, vec![egui::Event::Text("Kunden/IT".into())]);
        assert_eq!(dlg.name, "Kunden/IT");
        assert_eq!(PathBuf::from(&dlg.path), data.join("Kunden_IT.rdpdb"), "folgt dem Namen");
        // Pfad von Hand ändern
        let fields = pass(&mut app, &mut dlg, Vec::new());
        let path_field = field(&fields, &dlg.path.clone());
        click(&mut app, &mut dlg, path_field);
        pass(&mut app, &mut dlg, vec![egui::Event::Key { key: egui::Key::End, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        pass(&mut app, &mut dlg, vec![egui::Event::Text("x".into())]);
        let manual = dlg.path.clone();
        assert!(manual.ends_with(".rdpdbx"), "von Hand: {manual}");
        // Neuer Name: Pfad bleibt
        let fields = pass(&mut app, &mut dlg, Vec::new());
        click(&mut app, &mut dlg, field(&fields, "Kunden/IT"));
        pass(&mut app, &mut dlg, vec![egui::Event::Text("2".into())]);
        assert_ne!(dlg.name, "Kunden/IT", "Name geändert");
        assert_eq!(dlg.path, manual, "Pfad bleibt");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
