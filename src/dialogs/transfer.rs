//! Rückfragen des Dateitransfers (`crate::transfer`): Anmeldung, Schlüssel und Zertifikate,
//! vorhandene Dateien, bearbeitete Dateien. Dazu die Dialoge aus der Ansicht: Name, Rechte, Löschen.
//! Eine Sitzung mit offener Frage wartet; `ask_pending` stellt sie je Bild höchstens einmal.

use super::vnc::close_session_tab;
use crate::app::{App, DialogView};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::transfer::{view::Action, Question, Side, TransferTab};
use crate::ui_util::{self, caption};
use egui::{vec2, RichText, Ui};
use transfer_core::exists::Act;
use transfer_core::files;
use transfer_core::remote::{local_name, Cmd, TrustRequest};

/// Sitzung und ihre laufende Nummer, solange der Dialog zu ihr gehört. `None` bei Fotos.
type Waiting = Option<(u64, u64)>;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Login,
    Trust,
    Exists,
    Upload,
}

fn kind(q: &Question) -> Kind {
    match q {
        Question::Login { .. } => Kind::Login,
        Question::Trust { .. } => Kind::Trust,
        Question::Exists { .. } => Kind::Exists,
        Question::Upload { .. } => Kind::Upload,
    }
}

/// Einmal je Bild nach `Sessions::tick`. Gesperrt bleibt alles stehen; Sperren schließt offene
/// Dialoge, danach wird neu gefragt (`TransferTab::asked`).
pub fn ask_pending(app: &mut App) {
    if app.locked {
        return;
    }
    let stand = app.dialog_stand();
    let ids: Vec<u64> = app.sessions.list.iter().filter(|s| s.transfer.as_ref().is_some_and(|x| x.question.is_some() && x.asked != Some(stand))).map(|s| s.id).collect();
    for id in ids {
        let Some(s) = app.sessions.get_mut(id) else { continue };
        let name = s.spec.name.clone();
        let Some(x) = s.transfer.as_mut() else { continue };
        x.asked = Some(stand);
        let session = Some((id, x.serial));
        let host = x.host_id();
        let dlg: Box<dyn DialogView> = match x.question.as_ref() {
            Some(Question::Login { failed }) => Box::new(LoginDlg { session, name, host, again: false, failed: failed.clone(), user: x.user().to_string(), password: String::new(), focus: true }),
            Some(Question::Trust { req, changed }) => Box::new(TrustDlg { session, name, host, req: req.clone(), changed: *changed, old: x.tls_known.clone(), sure: false }),
            Some(Question::Exists { info, .. }) => Box::new(ExistsDlg {
                session,
                file: info.name.clone(),
                dst: info.dst.clone(),
                sizes: (info.src_size, info.dst_size),
                dates: (info.src_date, info.dst_date),
                all: false,
                asked: std::time::Instant::now(),
            }),
            Some(Question::Upload { name, .. }) => Box::new(UploadDlg { session, file: name.clone(), always: false }),
            None => continue,
        };
        app.open_dialog(dlg);
    }
}

/// Die Sitzung, solange sie noch auf diese Art Antwort wartet
fn waiting(app: &mut App, (id, serial): (u64, u64), k: Kind) -> Option<&mut TransferTab> {
    app.sessions.transfer_mut(id).filter(|x| x.serial == serial && x.question.as_ref().is_some_and(|q| kind(q) == k))
}

fn window(title: &str, id: impl std::hash::Hash + std::fmt::Debug, w: (f32, f32)) -> egui::Window<'static> {
    egui::Window::new(title.to_string()).id(egui::Id::unique(id)).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(w.0).max_width(w.1)
}

// ---- Anmeldung ---------------------------------------------------------------

/// Benutzer und Kennwort für diese Sitzung. Ein hinterlegtes Kennwort steht nie im Feld.
struct LoginDlg {
    session: Waiting,
    name: String,
    host: String,
    /// "Andere Anmeldung" nach einem Fehler: die Sitzung wartet nicht, Abbrechen ändert nichts
    again: bool,
    failed: Option<String>,
    user: String,
    password: String,
    focus: bool,
}

/// "Andere Anmeldung..." im Balken einer gescheiterten Verbindung
pub fn open_login(app: &mut App, id: u64) {
    let Some(s) = app.sessions.get(id) else { return };
    let Some(x) = s.transfer.as_ref() else { return };
    let d = LoginDlg { session: Some((id, x.serial)), name: s.spec.name.clone(), host: x.host_id(), again: true, failed: None, user: x.user().to_string(), password: String::new(), focus: true };
    app.open_dialog(Box::new(d));
}

impl DialogView for LoginDlg {
    fn modal(&self) -> bool {
        false
    }

    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if let Some(s) = self.session {
            let there = if self.again { app.sessions.transfer_mut(s.0).is_some_and(|x| x.serial == s.1) } else { waiting(app, s, Kind::Login).is_some() };
            if !there {
                return false;
            }
        }
        let title = t("Anmeldung am Server", "Sign in to server");
        let pal = app.pal;
        let (mut open, mut ok, mut cancel) = (true, false, false);
        ui_util::titled(ctx, window(title, ("transfer_login", self.session), (340.0, 420.0)), Glyph::Key, title, Some(&mut open), |ui| {
            ui.label(RichText::new(format!("{} ({})", self.name, self.host)).color(pal.label_blue).size(14.0));
            if let Some(f) = &self.failed {
                ui.add(egui::Label::new(RichText::new(f).color(pal.danger)).wrap());
            }
            ui.add_space(4.0);
            let mut enter = false;
            caption(ui, t("Benutzername", "User name"));
            let u = ui_util::text_full(ui, &mut self.user, true);
            caption(ui, t("Kennwort", "Password"));
            let p = ui_util::password_full(ui, &mut self.password, true);
            if std::mem::take(&mut self.focus) {
                if self.user.is_empty() { &u } else { &p }.request_focus();
            }
            for r in [&u, &p] {
                enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            }
            ui.label(RichText::new(t("Gilt nur für diese Verbindung und wird nicht gespeichert.", "Only used for this connection, not saved.")).color(pal.text_weak));
            ui.add_space(8.0);
            let ready = !self.user.trim().is_empty() && !self.password.is_empty();
            ui_util::footer_row(ui, |ui| {
                let r = ui_util::button_group(ui, &[(&Glyph::Connect, t("Anmelden", "Sign in"), ready), (&Glyph::Cancel, t("Abbrechen", "Cancel"), true)]);
                let main = ui_util::why(r[0].clone(), ui_util::missing(&[(self.user.trim().is_empty(), t("Benutzername", "User name")), (self.password.is_empty(), t("Kennwort", "Password"))]).as_deref());
                ok = ready && (main.clicked() || enter);
                cancel = r[1].clicked();
            });
        });
        let done = ok || cancel || !open;
        if let Some(s) = self.session.filter(|_| done) {
            if ok {
                if let Some(x) = app.sessions.transfer_mut(s.0) {
                    x.set_login(&self.user, &self.password);
                }
                if self.again {
                    app.sessions.transfer_reconnect(s.0);
                }
            } else if !self.again {
                close_session_tab(app, s.0);
            }
        }
        !done
    }
}

// ---- Schlüssel und Zertifikate ------------------------------------------------

struct TrustDlg {
    session: Waiting,
    name: String,
    host: String,
    req: TrustRequest,
    changed: bool,
    /// Bisheriger Fingerabdruck eines Zertifikats
    old: Option<String>,
    /// Bei geändertem Schlüssel: Haken "ist geklärt"
    sure: bool,
}

impl DialogView for TrustDlg {
    fn modal(&self) -> bool {
        false
    }

    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.session.is_some_and(|s| waiting(app, s, Kind::Trust).is_none()) {
            return false;
        }
        let ssh = self.req.host_key.is_some();
        let (title, text) = match (self.changed, ssh) {
            (true, true) => (
                t("Server hat einen anderen Schlüssel", "Server has a different key"),
                t(
                    "Der Server weist sich mit einem anderen Schlüssel aus als bisher. Entweder wurde er neu aufgesetzt, oder jemand gibt sich für ihn aus und bekäme die Anmeldung. Ohne Erklärung dafür abbrechen.",
                    "The server identifies itself with a different key than before. Either it was reinstalled, or someone is impersonating it and would get the sign-in. Cancel if there is no explanation.",
                ),
            ),
            (true, false) => (
                t("Server hat ein anderes Zertifikat", "Server has a different certificate"),
                t(
                    "Das Zertifikat ist nicht das bisher bestätigte. Entweder wurde es erneuert, oder jemand gibt sich für den Server aus und bekäme die Anmeldung. Ohne Erklärung dafür abbrechen.",
                    "The certificate is not the one confirmed before. Either it was renewed, or someone is impersonating the server and would get the sign-in. Cancel if there is no explanation.",
                ),
            ),
            (false, true) => (
                t("Neuer Server", "New server"),
                t(
                    "Dieser Server ist auf diesem PC noch nicht bekannt. Fingerabdruck mit dem vergleichen, den der Server selbst anzeigt, und nur bestätigen, wenn er übereinstimmt. Er steht danach in known_hosts und gilt auch für das Terminal.",
                    "This server is not known on this PC yet. Compare the fingerprint with the one the server itself shows and only confirm if it matches. It is then stored in known_hosts and also applies to the terminal.",
                ),
            ),
            (false, false) => (
                t("Unbekanntes Zertifikat", "Unknown certificate"),
                t(
                    "Das Zertifikat des Servers stammt von keiner bekannten Stelle oder passt nicht zum Namen. Bei eigenen Servern ist das normal: Fingerabdruck vergleichen und nur bestätigen, wenn er stimmt.",
                    "The server's certificate is not from a known authority or does not match the name. This is normal for your own servers: compare the fingerprint and only confirm if it matches.",
                ),
            ),
        };
        let pal = app.pal;
        let warn = self.changed;
        let glyph = if warn { Glyph::Warning } else { Glyph::Shield };
        let (mut open, mut ok, mut cancel) = (true, false, false);
        ui_util::titled(ctx, window(title, ("transfer_trust", self.session), (460.0, 520.0)), glyph, title, Some(&mut open), |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), egui::Sense::hover());
                crate::icons::paint(ui.painter(), r, glyph, pal.dark);
                ui.vertical(|ui| {
                    ui.label(RichText::new(format!("{} ({})", self.name, self.host)).strong());
                    let text = RichText::new(text);
                    ui.add(egui::Label::new(if warn { text.color(pal.danger) } else { text }).wrap());
                });
            });
            ui.add_space(6.0);
            let value = |ui: &mut egui::Ui, head: &str, v: &str| {
                ui.label(head);
                ui.add(egui::Label::new(RichText::new(v).monospace().size(11.5)).wrap());
                ui.add_space(4.0);
            };
            if let Some(old) = self.old.as_ref().filter(|_| warn && !ssh) {
                value(ui, t("Bisher:", "Until now:"), old);
            }
            value(ui, if warn { t("Jetzt:", "Now:") } else { t("Fingerabdruck:", "Fingerprint:") }, &self.req.fingerprint);
            if !self.req.reason.is_empty() {
                value(ui, if ssh { t("Art des Schlüssels:", "Key type:") } else { t("Grund:", "Reason:") }, &self.req.reason);
            }
            if warn {
                ui.checkbox(&mut self.sure, if ssh { t("Der Wechsel ist geklärt, der neue Schlüssel gehört zu diesem Server", "The change is explained, the new key belongs to this server") } else { t("Der Wechsel ist geklärt, das neue Zertifikat gehört zu diesem Server", "The change is explained, the new certificate belongs to this server") });
            }
            ui.add_space(6.0);
            ui.separator();
            ui_util::footer_row(ui, |ui| {
                let button = if warn && ssh {
                    t("Neuen Schlüssel übernehmen", "Accept new key")
                } else if warn {
                    t("Neues Zertifikat übernehmen", "Accept new certificate")
                } else { t("Fingerabdruck stimmt", "Fingerprint matches") };
                let (o, c) = ui_util::main_or_why(ui, button, (warn && !self.sure).then(|| t("Erst den Haken setzen, dass der Wechsel geklärt ist.", "First check that the change is explained.")), t("Abbrechen", "Cancel"));
                ok = o.clicked();
                cancel = c.clicked();
            });
        });
        let done = ok || cancel || !open;
        if let Some(s) = self.session.filter(|_| done) {
            if ok {
                if !ssh {
                    app.db_reg.tls_hosts.insert(self.host.clone(), self.req.fingerprint.clone());
                    app.save_reg();
                }
                if let Some(x) = waiting(app, s, Kind::Trust) {
                    x.trust();
                }
            } else {
                close_session_tab(app, s.0);
            }
        }
        !done
    }
}

// ---- Vorhandene Dateien --------------------------------------------------------

struct ExistsDlg {
    session: Waiting,
    file: String,
    dst: String,
    /// Quelle, Ziel
    sizes: (u64, u64),
    dates: (Option<chrono::NaiveDateTime>, Option<chrono::NaiveDateTime>),
    all: bool,
    asked: std::time::Instant,
}

impl DialogView for ExistsDlg {
    fn modal(&self) -> bool {
        false
    }

    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.session.is_some_and(|s| waiting(app, s, Kind::Exists).is_none()) {
            return false;
        }
        let title = t("Datei gibt es schon", "File already exists");
        let pal = app.pal;
        let mut open = true;
        let mut act = None;
        // Jede Rückfrage bekommt ihr eigenes Fenster: zwei hintereinander sind sonst dasselbe
        ui_util::titled(ctx, window(title, ("transfer_exists", self.session, self.asked), (470.0, 560.0)), Glyph::Help, title, Some(&mut open), |ui| {
            ui.label(RichText::new(&self.file).strong().size(14.0));
            ui.add(egui::Label::new(RichText::new(&self.dst).color(pal.text_weak)).wrap());
            ui.add_space(6.0);
            egui::Grid::new("transfer_exists_grid").num_columns(3).spacing(vec2(18.0, 4.0)).show(ui, |ui| {
                let date = |d: Option<chrono::NaiveDateTime>| files::date(&d.map(files::utc_to_local_now_offset));
                for (head, size, d) in [(t("Neu", "New"), self.sizes.0, self.dates.0), (t("Vorhanden", "Existing"), self.sizes.1, self.dates.1)] {
                    ui.label(head);
                    ui.label(files::size_total(size));
                    ui.label(date(d));
                    ui.end_row();
                }
            });
            ui.add_space(6.0);
            ui.checkbox(&mut self.all, t("Für alle weiteren Dateien, bis die Warteschlange leer ist", "For all further files until the queue is empty"));
            ui.add_space(8.0);
            ui_util::footer_row(ui, |ui| {
                let resume = self.sizes.0 > self.sizes.1 && self.sizes.1 > 0;
                let r = ui_util::button_group(
                    ui,
                    &[
                        (&Glyph::Save, t("Überschreiben", "Overwrite"), true),
                        (&Glyph::Connect, t("Fortsetzen", "Resume"), resume),
                        (&Glyph::Copy, t("Umbenennen", "Rename"), true),
                        (&Glyph::Cancel, t("Überspringen", "Skip"), true),
                    ],
                );
                for (i, a) in [Act::Overwrite, Act::Resume, Act::Rename, Act::Skip].into_iter().enumerate() {
                    if r[i].clicked() {
                        act = Some(a);
                    }
                }
            });
        });
        let all = self.all && act.is_some();
        let act = act.or((!open).then_some(Act::Skip));
        if let (Some(a), Some(s)) = (act, self.session) {
            if let Some(x) = waiting(app, s, Kind::Exists) {
                x.answer_exists(a, all);
            }
        }
        act.is_none()
    }
}

// ---- Bearbeitete Datei ----------------------------------------------------------

struct UploadDlg {
    session: Waiting,
    file: String,
    always: bool,
}

impl DialogView for UploadDlg {
    fn modal(&self) -> bool {
        false
    }

    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.session.is_some_and(|s| waiting(app, s, Kind::Upload).is_none()) {
            return false;
        }
        let title = t("Datei geändert", "File changed");
        let (mut open, mut ok, mut cancel) = (true, false, false);
        ui_util::titled(ctx, window(title, ("transfer_upload", self.session, &self.file), (380.0, 460.0)), Glyph::Edit, title, Some(&mut open), |ui| {
            ui.add(egui::Label::new(tf("{} wurde gespeichert. Auf den Server hochladen?", "{} has been saved. Upload it to the server?", &[&self.file])).wrap());
            ui.add_space(4.0);
            ui.checkbox(&mut self.always, t("Bei dieser Datei immer hochladen", "Always upload this file"));
            ui.add_space(8.0);
            ui_util::footer_row(ui, |ui| {
                let (o, c) = ui_util::main_and_cancel(ui, t("Hochladen", "Upload"), true, t("Nicht jetzt", "Not now"));
                ok = o.clicked();
                cancel = c.clicked();
            });
        });
        let done = ok || cancel || !open;
        if let Some(s) = self.session.filter(|_| done) {
            if let Some(x) = waiting(app, s, Kind::Upload) {
                x.answer_upload(ok, ok && self.always);
            }
        }
        !done
    }
}

// ---- Aus der Ansicht -------------------------------------------------------------

/// Was `TransferTab::show` nicht selbst erledigt
pub fn run(app: &mut App, id: u64, a: Action) {
    let Some(x) = app.sessions.transfer_mut(id) else { return };
    let serial = x.serial;
    match a {
        Action::Error(e) => {
            let name = app.sessions.get(id).map(|s| s.spec.name.clone()).unwrap_or_default();
            app.error(&name, &e);
        }
        Action::Terminal => app.open_shell_for(id),
        Action::Login => open_login(app, id),
        Action::Reconnect => app.sessions.transfer_reconnect(id),
        Action::NewFolder(side) => {
            let taken = x.pane(side).entries.iter().map(|e| e.name.clone()).collect();
            let dir = x.pane(side).path.clone();
            app.open_dialog(Box::new(NameDlg { session: (id, serial), side, from: None, dir, text: t("Neuer Ordner", "New folder").into(), taken, focus: true }));
        }
        Action::Rename(side, from) => {
            let taken = x.pane(side).entries.iter().map(|e| e.name.clone()).filter(|n| *n != from).collect();
            let dir = x.pane(side).path.clone();
            app.open_dialog(Box::new(NameDlg { session: (id, serial), side, dir, text: from.clone(), from: Some(from), taken, focus: true }));
        }
        Action::Rights => {
            let items = x.remote.chosen();
            if items.is_empty() {
                return;
            }
            let dlg = RightsDlg::new((id, serial), x.remote.path.clone(), &items, &x.remote.entries, x.accounts());
            app.open_dialog(Box::new(dlg));
        }
        Action::Delete(side) => {
            let items = x.pane(side).chosen();
            let path = x.pane(side).path.clone();
            let what = match items.as_slice() {
                [] => return,
                [e] if e.is_dir => tf("Den Ordner \"{}\" mit allem darin", "The folder \"{}\" with everything in it", &[&e.name]),
                [e] => format!("\"{}\"", e.name),
                v => tf("{} Einträge", "{} items", &[&v.len().to_string()]),
            };
            let text = if side == Side::Local && x.recycles() {
                tf("{} in den Papierkorb verschieben?", "Move {} to the recycle bin?", &[&what])
            } else if side == Side::Local {
                tf("{} endgültig löschen? Hier gibt es keinen Papierkorb.", "Delete {} permanently? There is no recycle bin here.", &[&what])
            } else {
                tf("{} auf dem Server endgültig löschen?", "Delete {} on the server permanently?", &[&what])
            };
            app.ask(
                t("Löschen", "Delete"),
                &text,
                Box::new(move |app: &mut App| {
                    if let Some(x) = same_folder(app, (id, serial), side, &path) {
                        x.delete(side, items);
                    }
                }),
            );
        }
        Action::Move { side, names, folder } => {
            let path = x.pane(side).path.clone();
            let what = if let [n] = names.as_slice() { format!("\"{n}\"") } else { tf("{} Einträge", "{} items", &[&names.len().to_string()]) };
            app.ask(
                t("Verschieben", "Move"),
                &tf("{} in den Ordner \"{}\" verschieben?", "Move {} to the folder \"{}\"?", &[&what, &folder]),
                Box::new(move |app: &mut App| {
                    if let Some(x) = same_folder(app, (id, serial), side, &path) {
                        x.move_into(side, names, &folder);
                    }
                }),
            );
        }
    }
}

/// Die Sitzung, wenn noch derselbe Ordner offen ist: Namen gelten immer für den offenen Ordner, und
/// eine Antwort darf nie einen gleichnamigen Eintrag woanders treffen
fn same_folder<'a>(app: &'a mut App, (id, serial): (u64, u64), side: Side, path: &str) -> Option<&'a mut TransferTab> {
    let title = t("Dateitransfer", "File transfer");
    let same = app.sessions.transfer_mut(id).is_some_and(|x| x.serial == serial && x.pane(side).path == path);
    if !same {
        app.error(title, t("Der Ordner wurde inzwischen gewechselt, es wurde nichts geändert.", "The folder has changed in the meantime, nothing was changed."));
        return None;
    }
    app.sessions.transfer_mut(id)
}

/// Neuer Ordner oder Umbenennen (`from`)
struct NameDlg {
    session: (u64, u64),
    side: Side,
    dir: String,
    from: Option<String>,
    text: String,
    /// Namen, die es im Ordner schon gibt
    taken: Vec<String>,
    focus: bool,
}

/// Warum der Name nicht geht
fn name_error(side: Side, name: &str, taken: &[String]) -> Option<String> {
    if name.is_empty() {
        return Some(String::new());
    }
    let bad = match side {
        Side::Local => local_name(name) != name,
        Side::Remote => name.contains(['/', '\0', '\r', '\n']) || name == "." || name == "..",
    };
    if bad {
        return Some(t("Der Name enthält Zeichen, die hier nicht gehen.", "The name contains characters that are not allowed here.").into());
    }
    let same = |n: &String| if side == Side::Local { n.to_lowercase() == name.to_lowercase() } else { n == name };
    taken.iter().any(same).then(|| t("Den Namen gibt es hier schon.", "This name already exists here.").into())
}

impl DialogView for NameDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let title = if self.from.is_some() { t("Umbenennen", "Rename") } else { t("Neuer Ordner", "New folder") };
        let pal = app.pal;
        let (mut open, mut ok, mut cancel) = (true, false, false);
        ui_util::titled(ctx, window(title, ("transfer_name", self.session), (360.0, 420.0)), if self.from.is_some() { Glyph::Edit } else { Glyph::Folder }, title, Some(&mut open), |ui| {
            caption(ui, t("Name", "Name"));
            let out = egui::TextEdit::singleline(&mut self.text).desired_width(f32::INFINITY).show(ui);
            if std::mem::take(&mut self.focus) {
                out.response.request_focus();
                // Wie im Explorer: der Name ohne Endung ist gewählt
                let stem = self.text.rfind('.').filter(|p| *p > 0 && self.from.is_some()).map_or(self.text.chars().count(), |p| self.text[..p].chars().count());
                let mut state = out.state;
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(stem))));
                state.store(ui.ctx(), out.response.id);
            }
            let name = self.text.trim();
            let why = name_error(self.side, name, &self.taken);
            ui.label(RichText::new(why.as_deref().unwrap_or(" ")).color(pal.danger));
            let ready = why.is_none() && self.from.as_deref() != Some(name);
            let enter = out.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui_util::footer_row(ui, |ui| {
                let reason = why.as_deref().unwrap_or(t("Der Name ist noch der alte.", "The name is still the old one."));
                let (o, c) = ui_util::main_or_why(ui, if self.from.is_some() { t("Umbenennen", "Rename") } else { t("Anlegen", "Create") }, (!ready).then_some(reason), t("Abbrechen", "Cancel"));
                ok = ready && (o.clicked() || enter);
                cancel = c.clicked();
            });
        });
        if ok {
            let (side, name) = (self.side, self.text.trim().to_string());
            if let Some(x) = same_folder(app, self.session, side, &self.dir) {
                match &self.from {
                    Some(from) => x.rename(side, from, &name),
                    None => x.make_dir(side, &name),
                }
            }
        }
        open && !ok && !cancel
    }
}

/// Unix-Rechte aus "-rw-r--r--", samt UID, GID und Sticky
fn parse_mode(attrib: &str) -> Option<u32> {
    let c: Vec<char> = attrib.chars().collect();
    if c.len() < 10 {
        return None;
    }
    let plain: u32 = (0..9).filter(|i| !matches!(c[i + 1], '-' | 'S' | 'T')).map(|i| 0o400 >> i).sum();
    let special: u32 = [(3, 0o4000), (6, 0o2000), (9, 0o1000)].into_iter().filter(|(i, _)| matches!(c[*i], 's' | 'S' | 't' | 'T')).map(|(_, b)| b).sum();
    Some(plain | special)
}

/// Rechte für Dateien oder für Ordner: Kästchen und Zahl
struct Mode {
    now: u32,
    before: u32,
    octal: String,
}

impl Mode {
    fn new(m: u32) -> Mode {
        Mode { now: m, before: m, octal: format!("{m:04o}") }
    }

    fn valid(&self) -> bool {
        u32::from_str_radix(self.octal.trim(), 8).is_ok_and(|m| m <= 0o7777)
    }

    fn show(&mut self, ui: &mut Ui, title: &str, on: bool) {
        ui.add_enabled_ui(on, |ui| {
            ui_util::group_box(ui, title, |ui| {
                let who = [(t("Besitzer", "Owner"), t("UID festlegen", "Set UID"), 0o4000, 6), (t("Gruppe", "Group"), t("GID festlegen", "Set GID"), 0o2000, 3), (t("Öffentlich", "Public"), t("Fest (Sticky)", "Sticky"), 0o1000, 0)];
                ui.columns(3, |cols| {
                    for (ui, (name, special, bit, shift)) in cols.iter_mut().zip(who) {
                        ui_util::group_box(ui, name, |ui| {
                            self.bit(ui, special, bit);
                            ui.separator();
                            for (b, name) in [(4, t("Lesen", "Read")), (2, t("Schreiben", "Write")), (1, t("Ausführen", "Execute"))] {
                                self.bit(ui, name, b << shift);
                            }
                        });
                    }
                });
                ui.horizontal(|ui| {
                    if ui.add(egui::TextEdit::singleline(&mut self.octal).desired_width(56.0)).changed() && self.valid() {
                        self.now = u32::from_str_radix(self.octal.trim(), 8).unwrap_or(self.now);
                    }
                    let text = RichText::new(t("Oktal (z. B. 0755)", "Octal (e.g. 0755)"));
                    ui.label(if self.valid() { text } else { text.color(ui.visuals().error_fg_color) });
                });
            });
        });
    }

    fn bit(&mut self, ui: &mut Ui, name: &str, bit: u32) {
        let mut on = self.now & bit != 0;
        if ui.checkbox(&mut on, name).changed() {
            self.now ^= bit;
            self.octal = format!("{:04o}", self.now);
        }
    }
}

/// Besitzer oder Gruppe: Name oder Nummer, daneben die Auswahl
struct Owner {
    text: String,
    before: String,
    known: Vec<(String, u32)>,
}

impl Owner {
    /// `values`: was die gewählten Einträge haben. Verschieden heißt leer, und leer ändert nichts.
    fn new<'a>(values: impl Iterator<Item = &'a String>, known: Vec<(String, u32)>) -> Owner {
        let v: std::collections::BTreeSet<&String> = values.collect();
        let text = if v.len() == 1 { v.into_iter().next().cloned().unwrap_or_default() } else { String::new() };
        let mut o = Owner { before: text.clone(), text, known: Vec::new() };
        o.learn(known);
        o
    }

    fn learn(&mut self, more: Vec<(String, u32)>) {
        self.known.extend(more.into_iter().filter(|(n, _)| !n.is_empty()));
        self.known.sort();
        self.known.dedup();
    }

    /// `Ok(None)`: nichts ändern, `Err`: diesen Namen kennt der Server nicht
    fn id(&self) -> Result<Option<u32>, ()> {
        let s = self.text.trim();
        if s.is_empty() || s == self.before.trim() {
            return Ok(None);
        }
        s.parse().ok().or_else(|| self.known.iter().find(|(n, _)| n == s).map(|k| k.1)).map(Some).ok_or(())
    }

    fn show(&mut self, ui: &mut Ui, name: &str) {
        ui.label(name);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.add(egui::TextEdit::singleline(&mut self.text).desired_width(170.0));
            ui.add_enabled_ui(!self.known.is_empty(), |ui| {
                egui::ComboBox::from_id_salt(("transfer_owner", name)).width(24.0).selected_text("").show_ui(ui, |ui| {
                    ui.set_min_width(190.0);
                    for (n, id) in &self.known {
                        let label = if *n == id.to_string() { n.clone() } else { format!("{n} ({id})") };
                        if ui.selectable_label(self.text == *n, label).clicked() {
                            self.text = n.clone();
                        }
                    }
                });
            });
            if self.id().is_err() {
                ui.add_space(6.0);
                ui.colored_label(ui.visuals().error_fg_color, t("Unbekannter Name", "Unknown name"));
            }
        });
        ui.end_row();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Apply {
    Both,
    Files,
    Folders,
}

struct RightsDlg {
    session: (u64, u64),
    dir: String,
    /// Name, ist Ordner, ist Link
    items: Vec<(String, bool, bool)>,
    apply: Apply,
    recurse: bool,
    files: Mode,
    folders: Mode,
    /// Nur SFTP kann den Besitzer ändern
    sftp: bool,
    owner: Owner,
    group: Owner,
    /// Namen vom Server, sie kommen nach dem Öffnen
    accounts: Option<std::sync::mpsc::Receiver<transfer_core::sftp::Accounts>>,
}

impl RightsDlg {
    /// Vorgaben je Art vom ersten gewählten Eintrag. Namen aus dem ganzen Ordner (`listing`), falls der
    /// Server seine Listen nicht hergibt.
    fn new(session: (u64, u64), dir: String, sel: &[files::FileEntry], listing: &[files::FileEntry], accounts: Option<std::sync::mpsc::Receiver<transfer_core::sftp::Accounts>>) -> RightsDlg {
        let first = |is_dir: bool, or: u32| Mode::new(sel.iter().find(|e| e.is_dir == is_dir).and_then(|e| parse_mode(&e.attrib)).unwrap_or(or));
        RightsDlg {
            session,
            dir,
            items: sel.iter().map(|e| (e.name.clone(), e.is_dir, e.is_link)).collect(),
            apply: Apply::Both,
            recurse: false,
            files: first(false, 0o644),
            folders: first(true, 0o755),
            sftp: accounts.is_some(),
            owner: Owner::new(sel.iter().map(|e| &e.owner), listing.iter().filter_map(|e| Some((e.owner.clone(), e.uid?))).collect()),
            group: Owner::new(sel.iter().map(|e| &e.group), listing.iter().filter_map(|e| Some((e.group.clone(), e.gid?))).collect()),
            accounts,
        }
    }

    /// Ist ein Ordner dabei, in den es rekursiv hineingeht? In Links nie, ihr Ziel kann überall liegen.
    fn has_tree(&self) -> bool {
        self.items.iter().any(|i| i.1 && !i.2)
    }

    /// Was die Auswahl trifft: (Dateien, Ordner)
    fn affects(&self) -> (bool, bool) {
        let has = |dir: bool| self.items.iter().any(|i| i.1 == dir);
        (self.apply != Apply::Folders && (has(false) || (self.recurse && self.has_tree())), self.apply != Apply::Files && has(true))
    }

    /// `None`, solange eine Angabe fehlt oder falsch ist
    fn command(&self) -> Option<Cmd> {
        let (files, dirs) = self.affects();
        if !(files || dirs) || (files && !self.files.valid()) || (dirs && !self.folders.valid()) {
            return None;
        }
        let (uid, gid) = if self.sftp { (self.owner.id().ok()?, self.group.id().ok()?) } else { (None, None) };
        // Ist nur der Besitzer neu, bleiben die Rechte je Eintrag, wie sie sind. Sonst bekämen alle die
        // des ersten.
        let changed = (files && self.files.now != self.files.before) || (dirs && self.folders.now != self.folders.before);
        let set_mode = changed || (uid.is_none() && gid.is_none());
        Some(Cmd::ChmodTree { items: self.items.clone(), mode: self.files.now, dir_mode: self.folders.now, recurse: self.recurse, files, dirs, set_mode, uid, gid })
    }
}

impl DialogView for RightsDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if let Some(a) = self.accounts.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.owner.learn(a.users);
            self.group.learn(a.groups);
            self.accounts = None;
        }
        let title = t("Rechte ändern", "Change rights");
        let (mut open, mut ok, mut cancel) = (true, false, false);
        ui_util::titled(ctx, window(title, ("transfer_rights", self.session), (430.0, 600.0)), Glyph::Lock, title, Some(&mut open), |ui| {
            let what = if let [(n, ..)] = self.items.as_slice() { n.clone() } else { tf("{} Einträge", "{} items", &[&self.items.len().to_string()]) };
            ui.add(egui::Label::new(RichText::new(what).strong()).truncate());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(t("Anwenden auf:", "Apply to:"));
                let choices = [(Apply::Both, t("Dateien und Ordner", "Files and folders")), (Apply::Files, t("Nur Dateien", "Files only")), (Apply::Folders, t("Nur Ordner", "Folders only"))];
                ui_util::combo(ui, "transfer_apply", 190.0, &mut self.apply, &choices.map(|(a, s)| (a, s.to_string())));
            });
            ui.add_enabled(self.has_tree(), egui::Checkbox::new(&mut self.recurse, t("Rekursiv auf Unterordner und Dateien anwenden", "Apply recursively to subfolders and files")))
                .on_hover_text(t("Verknüpfungen in den Ordnern bleiben unverändert, in verknüpfte Ordner geht es nicht hinein.", "Links inside the folders stay unchanged, linked folders are not entered."));
            ui.add_enabled_ui(self.sftp, |ui| {
                ui_util::group_box(ui, t("Besitzer und Gruppe", "Owner and group"), |ui| {
                    if self.sftp {
                        egui::Grid::new("transfer_owner_grid").num_columns(2).spacing(vec2(12.0, 5.0)).show(ui, |ui| {
                            self.owner.show(ui, t("Besitzer:", "Owner:"));
                            self.group.show(ui, t("Gruppe:", "Group:"));
                        });
                    } else {
                        ui.label(t("Lassen sich nur mit SFTP ändern.", "Can only be changed with SFTP."));
                    }
                });
            });
            let (files, dirs) = self.affects();
            self.files.show(ui, t("Dateien", "Files"), files);
            self.folders.show(ui, t("Ordner", "Folders"), dirs);
            ui.add_space(6.0);
            let valid = self.command().is_some();
            ui_util::footer_row(ui, |ui| {
                let (o, c) = ui_util::main_or_why(ui, t("Übernehmen", "Apply"), (!valid).then(|| t("Noch nichts geändert, oder eine Angabe ist unvollständig.", "Nothing changed yet, or an entry is incomplete.")), t("Abbrechen", "Cancel"));
                ok = o.clicked();
                cancel = c.clicked();
            });
        });
        if let (true, Some(cmd)) = (ok, self.command()) {
            if let Some(x) = same_folder(app, self.session, Side::Remote, &self.dir) {
                x.send(cmd);
            }
        }
        open && !ok && !cancel
    }
}

/// Fotos: `transferlogin`, `transfertrust`, `transferchanged`, `transferexists`, `transferrights`,
/// `transferowner`
pub fn open_demo(app: &mut App, which: &str) {
    let (name, host) = ("Webserver".to_string(), "srv-web01:22".to_string());
    let fp = "SHA256:EXEmBHZs3iC0MuSuVGJ5XwJbPjZyFmL8v3PpGm5l1Xw".to_string();
    match which {
        "transferlogin" => app.open_dialog(Box::new(LoginDlg { session: None, name, host, again: false, failed: None, user: "admin".into(), password: String::new(), focus: false })),
        "transfertrust" => {
            let req = TrustRequest { host: host.clone(), fingerprint: fp, reason: "UnknownIssuer".into(), host_key: None };
            app.open_dialog(Box::new(TrustDlg { session: None, name, host, req, changed: false, old: None, sure: false }))
        }
        "transferchanged" => {
            let req = TrustRequest { host: host.clone(), fingerprint: fp, reason: "UnknownIssuer".into(), host_key: None };
            app.open_dialog(Box::new(TrustDlg { session: None, name, host, req, changed: true, old: Some("SHA256:pQm0y4T3uYw8m1kq5vN2c7RrB6sZaXeLhDgFjKiOtUs".into()), sure: false }))
        }
        "transferrights" | "transferowner" => {
            let e = |name: &str, is_dir: bool, attrib: &str| files::FileEntry { name: name.into(), is_dir, attrib: attrib.into(), owner: "root".into(), group: "root".into(), uid: Some(0), gid: Some(0), ..Default::default() };
            let all = [e("backups", true, "drwxr-xr-x"), e("stacks_backup.sh", false, "-rwxr-xr-x")];
            let (tx, rx) = std::sync::mpsc::channel();
            let ids = |v: &[(&str, u32)]| v.iter().map(|(n, i)| (n.to_string(), *i)).collect();
            let _ = tx.send(transfer_core::sftp::Accounts { users: ids(&[("root", 0), ("www-data", 33), ("admin", 1000)]), groups: ids(&[("root", 0), ("www-data", 33), ("docker", 998)]) });
            let mut d = RightsDlg::new((0, 0), "/opt".into(), if which == "transferrights" { &all[..1] } else { &all }, &all, Some(rx));
            if which == "transferowner" {
                (d.recurse, d.group.text) = (true, "docker".into());
                d.owner.text = "wwwdata".into();
            }
            app.open_dialog(Box::new(d))
        }
        _ => {
            let day = |d| chrono::NaiveDate::from_ymd_opt(2026, 12, d).and_then(|x| x.and_hms_opt(14, 14, 0));
            app.open_dialog(Box::new(ExistsDlg { session: None, file: "index.html".into(), dst: "/var/www/html/index.html".into(), sizes: (18_240, 17_902), dates: (day(21), day(14)), all: false, asked: std::time::Instant::now() }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked_per_side() {
        let taken = vec!["Alt.txt".to_string()];
        assert!(name_error(Side::Local, "a:b", &[]).is_some());
        assert!(name_error(Side::Remote, "a:b", &[]).is_none());
        assert!(name_error(Side::Remote, "a/b", &[]).is_some() && name_error(Side::Remote, "..", &[]).is_some());
        assert!(name_error(Side::Local, "alt.TXT", &taken).is_some(), "Windows unterscheidet nicht");
        assert!(name_error(Side::Remote, "alt.TXT", &taken).is_none());
        assert!(name_error(Side::Remote, "", &[]).is_some());
    }

    #[test]
    fn rights_from_the_list() {
        assert_eq!(parse_mode("-rw-r--r--"), Some(0o644));
        assert_eq!(parse_mode("drwxr-x---"), Some(0o750));
        assert_eq!(parse_mode("-rwsr-Sr-t"), Some(0o7745));
        assert_eq!(parse_mode("drwxrwxrwt"), Some(0o1777));
        assert_eq!(parse_mode(""), None);
    }

    /// Wer nur den Besitzer ändert, lässt die Rechte in Ruhe. Dateien und Ordner lassen sich einzeln treffen.
    #[test]
    fn rights_dialog_sends_what_was_chosen() {
        let e = |name: &str, is_dir: bool, attrib: &str, owner: &str, uid| files::FileEntry { name: name.into(), is_dir, attrib: attrib.into(), owner: owner.into(), group: "root".into(), uid: Some(uid), gid: Some(0), ..Default::default() };
        let all = [e("d", true, "drwxr-x---", "root", 0), e("a", false, "-rw-r-----", "pat", 1000)];
        let (_tx, rx) = std::sync::mpsc::channel();
        let mut d = RightsDlg::new((1, 1), "/".into(), &all, &all, Some(rx));
        let sent = |d: &RightsDlg| match d.command() {
            Some(Cmd::ChmodTree { mode, dir_mode, recurse, files, dirs, set_mode, uid, gid, .. }) => Some((mode, dir_mode, recurse, files, dirs, set_mode, uid, gid)),
            _ => None,
        };
        assert_eq!((d.owner.text.as_str(), d.group.text.as_str()), ("", "root"), "verschiedene Besitzer: leer");
        assert_eq!(sent(&d), Some((0o640, 0o750, false, true, true, true, None, None)));
        d.owner.text = "pat".into();
        d.group.text = "33".into();
        assert_eq!(sent(&d), Some((0o640, 0o750, false, true, true, false, Some(1000), Some(33))));
        d.folders.now = 0o700;
        assert!(sent(&d).unwrap().5);
        d.owner.text = "www-data".into();
        assert_eq!(sent(&d), None, "unbekannter Name");
        d.owner.learn(vec![("www-data".into(), 33)]);
        assert_eq!(sent(&d).unwrap().6, Some(33));
        // Nur der Ordner ist gewählt: Dateien gibt es erst rekursiv
        let mut d = RightsDlg::new((1, 1), "/".into(), &all[..1], &all, None);
        assert_eq!(d.affects(), (false, true));
        d.apply = Apply::Files;
        assert_eq!(sent(&d), None);
        d.recurse = true;
        assert_eq!(sent(&d), Some((0o644, 0o750, true, true, false, true, None, None)));
        d.items[0].2 = true;
        assert_eq!(sent(&d), None, "in einen verlinkten Ordner geht es nicht hinein");
        d.items[0].2 = false;
        d.files.octal = "9".into();
        assert_eq!(sent(&d), None);
    }
}
