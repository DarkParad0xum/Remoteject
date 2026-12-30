//! Änderungsprotokoll (Sicherheit > Änderungsprotokoll, nur Administratoren): wer wann was an der
//! gemeinsamen Datenbank geändert hat. Nur lesend.

use super::logbook::{columns, date_field, fmt_stamp, head_cell, parse_date, table, text_cell};
use crate::app::{App, TabView};
use crate::dbfile::audit::{self, AuditEntry, BINNED, UNBINNED};
use crate::i18n::{lang, t, tf, Lang};
use crate::icons::{self, Glyph};
use crate::model::ROOT_FOLDER;
use crate::ui_util;
use egui::{vec2, Align, Layout, RichText, Sense, Stroke};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, TryRecvError};

struct Row {
    seq: i64,
    ts: String,
    when: String,
    user: String,
    kind: String,
    action: String,
    /// Worum es geht, samt geänderter Felder
    what: String,
    readable: bool,
    /// Ordner, in dem der Eintrag heute liegt
    place: String,
}

/// Darf das angemeldete Konto das Protokoll lesen? Auch offline.
pub fn allowed(app: &App) -> bool {
    app.db_ready() && app.db.file().is_some_and(|f| f.me().role == crate::dbfile::file::Role::Admin)
}

pub fn open(app: &mut App) {
    if allowed(app) {
        let v = AuditTab::new(app);
        app.open_tab(Box::new(v));
    }
}

/// Art des Eintrags, wie sie im Programm heißt.
fn kind_name(object_type: &str) -> &str {
    match object_type {
        "Ordner" => t("Ordner", "Folder"),
        "Verbindung" => t("Verbindung", "Connection"),
        "Zugangsdaten" => t("Anmeldedaten", "Credentials"),
        "Einstellungen" => t("Einstellungen", "Settings"),
        "Programm" => t("Externe Anwendung", "External application"),
        "Tastenfolge" => t("Tastenfolge", "Key sequence"),
        "Symbol" => t("Icon", "Icon"),
        "Konfiguration" => t("Konfiguration", "Configuration"),
        "Benutzer" => t("Benutzer", "User"),
        "Datenbank" => t("Datenbank", "Database"),
        o => o,
    }
}

/// Vorgänge, deren Name nicht aus Art und Tätigkeit besteht. Im Protokoll stehen sie deutsch.
fn action_english(a: &str) -> Option<&'static str> {
    Some(match a {
        "Benutzer angelegt" => "User created",
        "Benutzer geändert" => "User changed",
        "Box-Schlüssel signiert" => "Box key signed",
        "Datenbank angelegt" => "Database created",
        "Datenbank-Einstellungen geändert" => "Database settings changed",
        "Datenbankschlüssel erneuert" => "Database key renewed",
        "Eigenes Kennwort geändert" => "Own password changed",
        "Freigaben entzogen" => "Access revoked",
        "Kennwort zurückgesetzt" => "Password reset",
        "Konto entfernt" => "Account removed",
        "Name geändert" => "Renamed",
        "Notfallschlüssel bestätigt" => "Emergency key confirmed",
        "Notfallschlüssel eingerichtet" => "Emergency key set up",
        "Notfallschlüssel gewechselt" => "Emergency key changed",
        "Notfallzugriff hinterlegt" => "Emergency access stored",
        "OTP eingerichtet" => "OTP set up",
        "OTP entfernt" => "OTP removed",
        "OTP für den Server verpackt" => "OTP wrapped for the server",
        "OTP zurückgesetzt" => "OTP reset",
        "Ordner für alle freigegeben" => "Folder opened for everyone",
        "Ordner geschützt" => "Folder protected",
        "Persönlichen Bereich angelegt" => "Personal area created",
        "Persönlichen Bereich verworfen" => "Personal area discarded",
        "Persönlichen Bereich wiederhergestellt" => "Personal area restored",
        "Persönlichen Bereich übernommen" => "Personal area taken over",
        "Schlüsseldatei eingerichtet" => "Key file set up",
        "Schlüsseldatei entfernt" => "Key file removed",
        "Schlüsselerneuerung entfällt" => "Key renewal dropped",
        "Superadmin aktiviert" => "Superadmin activated",
        "Superadmin neu eingerichtet" => "Superadmin set up again",
        "Wiederherstellung des persönlichen Bereichs" => "Recovery of the personal area",
        "Wiederherstellungscode erneuert" => "Recovery code renewed",
        "Zugriff geändert" => "Access changed",
        _ => return None,
    })
}

/// Vorgang und Text für die Anzeige. "X gespeichert, Version 1" heißt angelegt, jede weitere
/// Version geändert; der Papierkorb steht als Anhang im Text.
fn readable(e: &AuditEntry) -> (String, String) {
    let kind = kind_name(&e.object_type);
    let text = e.details.as_deref().unwrap_or("");
    let (text, version) = match text.rsplit_once(", Version ") {
        Some((a, v)) if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => (a, Some(v)),
        _ => (text, None),
    };
    let text = plain_role(text);
    let text = text.as_str();
    let with = |verb: &str| format!("{kind} {verb}");
    if e.action.ends_with(" gespeichert") {
        // Beim Anlegen gibt es keinen Anhang, dann heißt der Eintrag so
        let noted = version != Some("1");
        if let Some(name) = text.strip_suffix(BINNED).filter(|_| noted) {
            return (with(t("in den Papierkorb gelegt", "moved to the recycle bin")), name.into());
        }
        if let Some(name) = text.strip_suffix(UNBINNED).filter(|_| noted) {
            return (with(t("aus dem Papierkorb geholt", "restored from the recycle bin")), name.into());
        }
        let verb = match version {
            Some("1") => t("angelegt", "created"),
            Some(_) => t("geändert", "changed"),
            None => t("gespeichert", "saved"),
        };
        return (with(verb), audit::shown_change(text));
    }
    if e.action.ends_with(" gelöscht") {
        return (with(t("endgültig gelöscht", "permanently deleted")), text.into());
    }
    if e.action.ends_with(" verschoben") {
        return (with(t("verschoben", "moved")), text.into());
    }
    (action_english(&e.action).filter(|_| lang() == Lang::En).map_or_else(|| e.action.clone(), |en| crate::i18n::translate(en).to_string()), text.into())
}

/// `[rolle=admin aktiv=1]` (`user_state_tag`, das Programm prüft daran die Rolle) in Worten.
fn plain_role(s: &str) -> String {
    use crate::dbfile::file::{user_state_tag, AccountState, Role};
    for role in [Role::Admin, Role::Editor, Role::Reader] {
        for state in AccountState::ALL {
            let tag = user_state_tag(role, state);
            if let Some(i) = s.rfind(&tag) {
                let words = if state == AccountState::Active { format!("[{}]", role.label()) } else { format!("[{}, {}]", role.label(), state.label()) };
                return format!("{}{words}{}", &s[..i], &s[i + tag.len()..]);
            }
        }
    }
    s.to_string()
}

fn rows(app: &App, entries: &[AuditEntry]) -> Vec<Row> {
    let users: HashMap<String, String> = app.db.file().map(|f| f.users().into_iter().map(|u| (u.id, u.username)).collect()).unwrap_or_default();
    let places = Places::new(app);
    entries
        .iter()
        .map(|e| {
            let (action, mut what) = readable(e);
            if what.is_empty() && e.object_type == "Benutzer" {
                what = users.get(&e.object_id).cloned().unwrap_or_default();
            }
            if e.details.is_none() {
                what = if e.no_access {
                    t("(kein Zugriff auf diesen Ordner)", "(no access to this folder)")
                } else {
                    t("(nicht mehr lesbar: Schutz des Ordners aufgehoben oder Ordner gelöscht)", "(no longer readable: folder protection lifted or folder deleted)")
                }
                .into();
            }
            Row {
                seq: e.seq,
                when: fmt_stamp(&e.ts),
                ts: e.ts.clone(),
                user: e.username.clone(),
                kind: kind_name(&e.object_type).to_string(),
                action,
                what: what.replace(['\r', '\n'], " "),
                readable: e.details.is_some(),
                place: places.of(e),
            }
        })
        .collect()
}

/// Heutiger Ort der Verbindungen und Ordner, nach ID (Kleinschreibung wie `same_id`).
struct Places {
    /// Elternordner je Verbindung
    conns: HashMap<String, String>,
    /// Name und Elternordner je Ordner
    folders: HashMap<String, (String, String)>,
}

impl Places {
    fn new(app: &App) -> Self {
        let low = |s: &str| s.to_lowercase();
        Places {
            conns: app.conns.iter().map(|c| (low(&c.id), low(&c.parent))).collect(),
            folders: app.folders.iter().map(|f| (low(&f.id), (f.title().to_string(), low(&f.parent)))).collect(),
        }
    }

    /// Ordner des Eintrags, von oben nach unten; leer, wenn es ihn nicht mehr gibt.
    fn of(&self, e: &AuditEntry) -> String {
        let (id, root) = (e.object_id.to_lowercase(), ROOT_FOLDER.to_lowercase());
        let mut cur = match e.object_type.as_str() {
            "Verbindung" => self.conns.get(&id),
            "Ordner" if id != root => self.folders.get(&id).map(|f| &f.1),
            _ => None,
        };
        let mut names: Vec<&str> = Vec::new();
        while let Some((id, (name, parent))) = cur.and_then(|id| self.folders.get_key_value(id)).filter(|_| names.len() < 64) {
            let top = *id == root;
            if !top || names.is_empty() {
                names.push(name);
            }
            cur = (!top).then_some(parent);
        }
        names.reverse();
        names.join(" / ")
    }
}

/// Foto (`REMOTEJECT_DIALOG=audit`): die Demo-Datenbank mit ein paar Änderungen. Schreibt, deshalb nur dort.
pub fn demo(app: &mut App) {
    if app.demo.is_none() {
        return;
    }
    if let Some(mut c) = app.conns.iter().find(|c| !c.deleted && !app.in_personal(&c.parent)).cloned() {
        c.target = "192.0.2.10".into();
        app.save_conn(c.clone());
        let name = std::mem::replace(&mut c.name, crate::i18n::sample("DC-01 alt", "DC-01 old").into());
        app.save_conn(c.clone());
        c.deleted = true;
        app.save_conn(c.clone());
        c.deleted = false;
        c.name = name;
        app.save_conn(c);
    }
    open(app);
}

pub struct AuditTab {
    rows: Vec<Row>,
    /// Alle Zeilen in der gewählten Reihenfolge, `view` davon die gefilterten
    order: Vec<usize>,
    view: Vec<usize>,
    /// Auswahl der Filter, aus den geladenen Zeilen
    users: Vec<(String, String)>,
    kinds: Vec<(String, String)>,
    hidden: usize,
    error: Option<String>,
    /// Prüfung der Signaturen im Hintergrund
    check: Option<Receiver<Result<usize, crate::fault::Fault>>>,
    checked: Option<Result<usize, crate::fault::Fault>>,
    start: String,
    end: String,
    user: String,
    kind: String,
    text: String,
    sort_col: Option<usize>,
    sort_asc: bool,
    selected: Option<i64>,
}

impl AuditTab {
    pub fn new(app: &App) -> Self {
        let today = chrono::Local::now().date_naive();
        let start = today.checked_sub_months(chrono::Months::new(3)).unwrap_or(today);
        let mut s = Self {
            rows: Vec::new(),
            order: Vec::new(),
            view: Vec::new(),
            users: Vec::new(),
            kinds: Vec::new(),
            hidden: 0,
            error: None,
            check: None,
            checked: None,
            start: start.format(crate::i18n::date_format()).to_string(),
            end: today.format(crate::i18n::date_format()).to_string(),
            user: String::new(),
            kind: String::new(),
            text: String::new(),
            sort_col: None,
            sort_asc: true,
            selected: None,
        };
        s.load(app);
        s
    }

    fn load(&mut self, app: &App) {
        self.rows.clear();
        self.hidden = 0;
        self.error = None;
        self.check = None;
        self.checked = None;
        let Some(f) = app.db.file() else { return };
        match f.audit_log() {
            Ok(l) => {
                self.rows = rows(app, &l.entries);
                self.hidden = l.hidden;
                let (tx, rx) = channel();
                let (path, ctx) = (f.path().to_path_buf(), app.ctx.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(audit::verify_file(&path));
                    ctx.request_repaint();
                });
                self.check = Some(rx);
            }
            Err(e) => self.error = Some(e.text),
        }
        self.users = self.options(t("Alle", "All"), |r| &r.user);
        self.kinds = self.options(t("Alle", "All"), |r| &r.kind);
        // Ein Filter auf etwas, das es nicht mehr gibt, zeigte sonst still nichts
        for (v, list) in [(&mut self.user, &self.users), (&mut self.kind, &self.kinds)] {
            if !list.iter().any(|(x, _)| x == v) {
                v.clear();
            }
        }
        self.apply_sort();
    }

    fn apply_filter(&mut self) {
        let from = parse_date(&self.start).map(|d| d.format("%Y-%m-%d").to_string());
        let to = parse_date(&self.end).map(|d| d.format("%Y-%m-%d").to_string());
        let q = self.text.trim().to_lowercase();
        let keep = |r: &Row| {
            let day = r.ts.get(..10).unwrap_or("");
            from.as_deref().is_none_or(|f| day >= f)
                && to.as_deref().is_none_or(|t| day <= t)
                && (self.user.is_empty() || self.user == r.user)
                && (self.kind.is_empty() || self.kind == r.kind)
                && (q.is_empty() || [&r.what, &r.action, &r.place, &r.user].iter().any(|s| s.to_lowercase().contains(&q)))
        };
        self.view = self.order.iter().copied().filter(|i| keep(&self.rows[*i])).collect();
    }

    /// Reihenfolge aller Zeilen nach der gewählten Spalte, danach der Filter. Getrennt, damit Tippen im
    /// Suchfeld nicht jedes Mal neu sortiert.
    fn apply_sort(&mut self) {
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        let text: Option<fn(&Row) -> &String> = match self.sort_col {
            Some(1) => Some(|r| &r.user),
            Some(2) => Some(|r| &r.action),
            Some(3) => Some(|r| &r.what),
            Some(4) => Some(|r| &r.place),
            _ => None,
        };
        if let Some(text) = text {
            order.sort_by_cached_key(|i| text(&self.rows[*i]).to_lowercase());
        } else if self.sort_col == Some(0) {
            // Die Nummer statt der Uhrzeit: die Uhren der PCs gehen verschieden
            order.sort_by_key(|i| self.rows[*i].seq);
        }
        if self.sort_col.is_some() && !self.sort_asc {
            order.reverse();
        }
        self.order = order;
        self.apply_filter();
    }

    /// Auswahlliste aus den vorkommenden Werten, leer = alle.
    fn options(&self, all: &str, of: impl Fn(&Row) -> &String) -> Vec<(String, String)> {
        let set: std::collections::BTreeSet<&String> = self.rows.iter().map(of).collect();
        std::iter::once((String::new(), all.to_string())).chain(set.into_iter().map(|s| (s.clone(), s.clone()))).collect()
    }

    fn export(&self, app: &mut App) {
        let title = t("Änderungsprotokoll", "Changelog");
        let Some(path) = rfd::FileDialog::new().add_filter(t("Textdatei", "Text file"), &["txt"]).set_file_name(format!("{title}.txt")).save_file() else { return };
        let mut out = String::from("\u{feff}");
        for r in self.view.iter().map(|i| &self.rows[*i]) {
            out += &[r.when.as_str(), &r.user, &r.action, &r.what, &r.place].map(|s| s.replace('\t', " ")).join("\t");
            out += "\r\n";
        }
        match std::fs::write(&path, out) {
            Ok(()) => app.info(title, &tf("{} Einträge gespeichert:\n{}", "{} entries saved:\n{}", &[&self.view.len().to_string(), &path.display().to_string()])),
            Err(e) => app.error(title, &e.to_string()),
        }
    }

    /// Kopfzeile: sind die Einträge echt? Fläche wie die Hinweiszeile des Logbuchs.
    fn banner(&mut self, ui: &mut egui::Ui, app: &App) {
        let got = match self.check.as_ref().map(|rx| rx.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => None,
            Some(Ok(r)) => Some(r),
            Some(Err(TryRecvError::Disconnected)) => Some(Err(t("Die Prüfung ist abgebrochen.", "The check was aborted.").into())),
        };
        if let Some(r) = got {
            self.check = None;
            self.checked = Some(r);
        }
        let pal = app.pal;
        let (glyph, text, color) = match (&self.error, &self.checked) {
            (Some(e), _) => (Glyph::Error, e.clone(), pal.danger),
            (None, Some(Err(e))) => (Glyph::Error, e.text.clone(), pal.danger),
            (None, Some(Ok(n))) => (Glyph::Check, tf("Das Protokoll ist unverändert, {} Einträge geprüft.", "The log is unaltered, {} entries checked.", &[&n.to_string()]), pal.text_weak),
            (None, None) => (Glyph::Info, t("Signaturen werden geprüft ...", "Checking signatures ...").to_string(), pal.text_weak),
        };
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        ui.painter().rect(r, 0.0, pal.grid_bg, Stroke::new(1.0, pal.grid_line), egui::StrokeKind::Inside);
        let icon = egui::Rect::from_min_size(egui::pos2(r.left() + 6.0, r.center().y - 8.0), vec2(16.0, 16.0));
        icons::paint(ui.painter(), icon, glyph, app.dark());
        ui.painter().with_clip_rect(r).text(egui::pos2(r.left() + 28.0, r.center().y), egui::Align2::LEFT_CENTER, text, egui::TextStyle::Body.resolve(ui.style()), color);
    }
}

impl TabView for AuditTab {
    fn title(&self) -> String {
        t("Änderungsprotokoll", "Changelog").to_string()
    }
    fn glyph(&self) -> Glyph {
        Glyph::History
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        // Herabgestuft oder abgemeldet, während der Tab offen war
        if !allowed(app) && !self.rows.is_empty() {
            self.load(app);
        }
        let pal = app.pal;
        egui::Panel::bottom("audit_footer").frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 6, bottom: 0 })).show(ui, |ui| {
            let mut changed = false;
            let field = |ui: &mut egui::Ui, w: f32, label: &str, add: &mut dyn FnMut(&mut egui::Ui)| {
                ui.allocate_ui_with_layout(vec2(w, 40.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_min_width(w);
                    ui.label(label);
                    add(ui);
                });
            };
            ui.horizontal_top(|ui| {
                for (label, v) in [(t("Von", "From"), &mut self.start), (t("Bis", "To"), &mut self.end)] {
                    let before = v.clone();
                    field(ui, 138.0, label, &mut |ui| date_field(ui, &pal, v));
                    changed |= *v != before;
                }
                field(ui, 130.0, t("Benutzer", "User"), &mut |ui| changed |= ui_util::combo(ui, "audit_user", 120.0, &mut self.user, &self.users));
                field(ui, 150.0, t("Art", "Type"), &mut |ui| changed |= ui_util::combo(ui, "audit_kind", 140.0, &mut self.kind, &self.kinds));
                field(ui, 170.0, t("Suche", "Search"), &mut |ui| changed |= ui.add(egui::TextEdit::singleline(&mut self.text).desired_width(160.0)).changed());
            });
            if changed {
                self.apply_filter();
            }
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                if ui_util::icon_button_w(ui, Glyph::Refresh, t("Aktualisieren", "Refresh"), self.check.is_none(), 100.0).clicked() {
                    self.load(app);
                }
                if ui_util::why(ui_util::icon_button(ui, Glyph::News, "Textlog", !self.view.is_empty()), self.view.is_empty().then(|| t("Es gibt keine Einträge.", "There are no entries."))).clicked() {
                    self.export(app);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut s = tf("{} Einträge", "{} entries", &[&self.view.len().to_string()]);
                    if self.hidden > 0 {
                        s += &tf(", {} aus persönlichen Bereichen anderer nicht angezeigt", ", {} from personal areas of others not shown", &[&self.hidden.to_string()]);
                    }
                    ui.label(RichText::new(s).color(pal.text_weak));
                });
            });
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            self.banner(ui, app);
            let h = ui.available_height() - 26.0;
            let cols = columns(ui.available_width(), &[1.0, 0.8, 1.4, 2.6, 1.2]);
            let heads = [t("Zeit", "Time"), t("Benutzer", "User"), t("Vorgang", "Action"), t("Eintrag", "Entry"), t("Ordner", "Folder")];
            let (mut clicked_head, mut clicked_row) = (None, None);
            egui::Frame::new().fill(pal.grid_bg).stroke(Stroke::new(1.0, pal.grid_line)).show(ui, |ui| {
                table(ui, "audit_table", cols, h)
                    .header(24.0, |mut head| {
                        for (i, name) in heads.iter().enumerate() {
                            head.col(|ui| {
                                if head_cell(ui, &pal, name, (self.sort_col == Some(i)).then_some(self.sort_asc)).clicked() {
                                    clicked_head = Some(i);
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(22.0, self.view.len(), |mut row| {
                            let r = &self.rows[self.view[row.index()]];
                            row.set_selected(self.selected == Some(r.seq));
                            row.col(|ui| text_cell(ui, &r.when));
                            row.col(|ui| text_cell(ui, &r.user));
                            row.col(|ui| text_cell(ui, &r.action));
                            row.col(|ui| {
                                let text = if r.readable { RichText::new(&r.what) } else { RichText::new(&r.what).color(pal.text_weak) };
                                ui.add(egui::Label::new(text).selectable(false).truncate());
                            });
                            row.col(|ui| text_cell(ui, &r.place));
                            if row.response().clicked() {
                                clicked_row = Some(r.seq);
                            }
                        });
                    });
            });
            if let Some(i) = clicked_head {
                self.sort_asc = if self.sort_col == Some(i) { !self.sort_asc } else { true };
                self.sort_col = Some(i);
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

    fn e(action: &str, kind: &str, details: &str) -> AuditEntry {
        AuditEntry { seq: 1, ts: "2026-12-17 10:00:00".into(), username: "admin".into(), action: action.into(), object_type: kind.into(), object_id: String::new(), details: Some(details.into()), no_access: false }
    }

    #[test]
    fn actions_are_readable() {
        let r = |a: &str, k: &str, d: &str| readable(&e(a, k, d));
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(r("Verbindung gespeichert", "Verbindung", "DC-01, Version 1"), s("Verbindung angelegt", "DC-01"));
        assert_eq!(r("Verbindung gespeichert", "Verbindung", "A, Version 7 (geändert: Ziel), Version 4"), s("Verbindung geändert", "A, Version 7 (geändert: Ziel)"));
        assert_eq!(r("Ordner gespeichert", "Ordner", "X (in den Papierkorb gelegt), Version 2"), s("Ordner in den Papierkorb gelegt", "X"));
        assert_eq!(r("Ordner gespeichert", "Ordner", "X (in den Papierkorb gelegt), Version 1"), s("Ordner angelegt", "X (in den Papierkorb gelegt)"));
        assert_eq!(r("Zugangsdaten gelöscht", "Zugangsdaten", "X"), s("Anmeldedaten endgültig gelöscht", "X"));
        assert_eq!(r("Symbol gespeichert", "Symbol", "I"), s("Icon gespeichert", "I"));
        assert_eq!(r("OTP zurückgesetzt", "Benutzer", "max"), s("OTP zurückgesetzt", "max"));
        assert_eq!(r("Benutzer geändert", "Benutzer", "max (Max) [rolle=reader aktiv=0]"), s("Benutzer geändert", "max (Max) [Leser, gesperrt]"));
    }

    /// Filter nach Person, Art, Zeitraum und Text; Leser kommen nicht hinein.
    #[test]
    fn filter_and_access() {
        let (_g, mut app) = crate::testutil::demo_app("audit-tab", None);
        demo(&mut app);
        let mut v = AuditTab::new(&app);
        assert!(v.error.is_none() && v.view.len() > 5);
        assert!(v.rows[0].action.contains("geändert") || v.rows[0].action.contains("geholt"), "{}", v.rows[0].action);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let checked = v.check.take().unwrap().recv_timeout(until - std::time::Instant::now()).unwrap();
        assert!(checked.is_ok(), "{checked:?}");
        v.text = "dc-01 ALT".into();
        v.apply_filter();
        assert!(!v.view.is_empty() && v.view.len() < v.rows.len());
        // Sortieren und Filtern vertragen sich
        v.sort_col = Some(0);
        v.sort_asc = true;
        v.apply_sort();
        assert!(v.view.windows(2).all(|w| v.rows[w[0]].seq < v.rows[w[1]].seq));
        v.user = "niemand".into();
        v.apply_filter();
        assert!(v.view.is_empty());
        v.user.clear();
        v.text.clear();
        v.end = "01.01.2020".into();
        v.start = "01.01.2019".into();
        v.apply_filter();
        assert!(v.view.is_empty());
        drop(app);
        let (_g2, app) = {
            drop(_g);
            crate::testutil::demo_app("audit-tab-leser", Some("leser"))
        };
        assert!(!allowed(&app));
        assert!(AuditTab::new(&app).error.is_some() && AuditTab::new(&app).rows.is_empty());
    }
}
