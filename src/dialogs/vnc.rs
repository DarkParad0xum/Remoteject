//! Rückfragen des eingebauten VNC-Viewers (`crate::vnc`): Fingerabdruck des Servers, fehlende
//! Anmeldedaten und die Fragen des SSH-Tunnels. Eine Sitzung mit offener Frage wartet; `ask_pending` beantwortet sie je Bild aus
//! dem, was bekannt ist, sonst mit einem Dialog.

use crate::app::{App, DialogView, Tab};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::ui_util::{self, caption};
use crate::vnc::ssh::{Ask, AskKind};
use crate::vnc::{Fingerprint, Question, VncTab};
use egui::{vec2, RichText};

/// Wie es mit einer wartenden Sitzung weitergeht.
#[derive(Debug, PartialEq)]
enum Next {
    /// Server in Ordnung, ohne Rückfrage
    Trust,
    /// Fingerabdruck bestätigen lassen: `old` der gemerkte, `new` der jetzige (`None`: der Server
    /// weist sich nicht mehr aus)
    AskKey { old: Option<String>, new: Option<Fingerprint> },
    /// Hinterlegte Anmeldung nehmen
    Send,
    AskLogin { user: bool, password: bool },
    /// Die Anmeldung ginge lesbar übers Netz: erst warnen, auch wenn sie hinterlegt ist
    AskOpen,
    /// Frage des SSH-Tunnels: immer an den Benutzer, das hinterlegte Kennwort ist da schon verbraucht
    AskSsh(Ask),
}

fn next(q: &Question, trusted: bool, known: Option<&str>, login: &(String, String)) -> Next {
    let old = known.map(str::to_string);
    match q {
        Question::Ssh(a) => Next::AskSsh(a.clone()),
        Question::Key(fp) if known == Some(fp.full.as_str()) => Next::Trust,
        Question::Key(fp) => Next::AskKey { old, new: Some(fp.clone()) },
        // Ein Server, der sich bisher ausgewiesen hat und es jetzt nicht tut, ist so verdächtig wie
        // ein anderer Schlüssel: sonst ließe sich die Prüfung einfach weglassen
        _ if !trusted && known.is_some() => Next::AskKey { old, new: None },
        _ if !trusted => Next::Trust,
        Question::Unverified => Next::Trust,
        Question::Credentials { open: true, .. } => Next::AskOpen,
        Question::Credentials { user, password, .. } => {
            let missing = (*user && login.0.is_empty(), *password && login.1.is_empty());
            match missing {
                (false, false) => Next::Send,
                (user, password) => Next::AskLogin { user, password },
            }
        }
    }
}

/// Einmal je Bild nach `Sessions::tick`. Gesperrt bleibt alles stehen; Sperren schließt offene
/// Dialoge, danach wird neu gefragt (`VncTab::asked`).
pub fn ask_pending(app: &mut App) {
    if app.locked {
        return;
    }
    let stand = app.dialog_stand();
    let ids: Vec<u64> = app.sessions.list.iter().filter(|s| s.vnc.as_ref().is_some_and(|v| v.question().is_some())).map(|s| s.id).collect();
    for id in ids {
        let Some((login, name)) = app.sessions.get(id).map(|s| (s.spec.login(), s.spec.name.clone())) else { continue };
        // Höchstens erst bestätigen, dann anmelden
        for _ in 0..2 {
            let known = app.sessions.vnc_mut(id).and_then(|v| app.db_reg.vnc_hosts.get(&v.host_id()).cloned());
            let Some(v) = app.sessions.vnc_mut(id) else { break };
            let Some(q) = v.question() else { break };
            let next = next(q, v.trusted(), known.as_deref(), &login);
            match next {
                Next::Trust => {
                    v.trust();
                    continue;
                }
                Next::Send => v.send_credentials(&login.0, &login.1),
                _ if v.asked == Some(stand) => {}
                Next::AskKey { old, new } => {
                    v.asked = Some(stand);
                    let (host, session) = (v.host_id(), Some((id, v.serial)));
                    app.open_dialog(Box::new(KeyDlg { session, name: name.clone(), host, old, new }));
                }
                Next::AskLogin { user, password } => {
                    v.asked = Some(stand);
                    let (host, session) = (v.host_id(), Some((id, v.serial)));
                    app.open_dialog(Box::new(LoginDlg { session, name: name.clone(), host, ask: (user, password), login: login.clone(), focus: true }));
                }
                Next::AskOpen => {
                    v.asked = Some(stand);
                    let (host, session) = (v.host_id(), Some((id, v.serial)));
                    let ssh = Some(v.ssh_name()).filter(|s| !s.is_empty());
                    app.open_dialog(Box::new(OpenDlg { session, name: name.clone(), host, ssh }));
                }
                Next::AskSsh(ask) => {
                    v.asked = Some(stand);
                    let (host, session) = (v.ssh_name(), Some((id, v.serial)));
                    app.open_dialog(Box::new(SshDlg { session, name: name.clone(), host, ask, input: Default::default(), focus: true, terminal: false }));
                }
            }
            break;
        }
    }
}

/// Die Sitzung des Dialogs, solange sie noch auf ihn wartet. `None` bei Fotos.
type Waiting = Option<(u64, u64)>;

fn waiting(app: &mut App, session: (u64, u64)) -> Option<&mut VncTab> {
    app.sessions.vnc_mut(session.0).filter(|v| v.serial == session.1 && v.question().is_some())
}

/// Abgebrochen: die Sitzung endet wie mit "Schließen" am Tab.
fn give_up(app: &mut App, session: Waiting) {
    let Some((id, _)) = session.filter(|s| waiting(app, *s).is_some()) else { return };
    close_session_tab(app, id);
}

/// Sitzung beenden wie mit "Schließen" am Tab
pub(crate) fn close_session_tab(app: &mut App, id: u64) {
    match app.tabs.iter().position(|t| matches!(t, Tab::Session { id: x } if *x == id)) {
        Some(i) => app.close_tab(i),
        None => app.sessions.close(id),
    }
}

/// Wer Fragen von ssh stellt: der SSH-Tunnel des eingebauten VNC-Viewers und das eingebaute
/// Terminal. `SshDlg` arbeitet nur hierüber.
pub(crate) trait SshAsker {
    /// Offene Frage von ssh
    fn ssh_ask(&self) -> Option<&Ask>;
    /// Antwort darauf; abgelehnt wird mit dem Ende der Sitzung
    fn answer_ssh(&mut self, text: &str);
}

impl SshAsker for VncTab {
    fn ssh_ask(&self) -> Option<&Ask> {
        match self.question() {
            Some(Question::Ssh(a)) => Some(a),
            _ => None,
        }
    }

    fn answer_ssh(&mut self, text: &str) {
        VncTab::answer_ssh(self, text)
    }
}

/// Wer in der Sitzung des Dialogs noch auf die Antwort von ssh wartet (gleiche Verbindung)
fn ssh_waiting(app: &mut App, (id, serial): (u64, u64)) -> Option<&mut dyn SshAsker> {
    let s = app.sessions.get_mut(id)?;
    if let Some(v) = s.vnc.as_mut().filter(|v| v.serial == serial) {
        return Some(v);
    }
    s.term.as_mut().filter(|t| t.serial == serial).map(|t| t as &mut dyn SshAsker)
}

struct KeyDlg {
    session: Waiting,
    name: String,
    host: String,
    old: Option<String>,
    new: Option<Fingerprint>,
}

impl KeyDlg {
    fn accept(&self, app: &mut App) {
        let Some(session) = self.session else { return };
        if waiting(app, session).is_none() {
            return;
        }
        // Ohne Ausweis gilt das Ja nur jetzt: der gemerkte Schlüssel bleibt, sonst käme beim nächsten
        // Mal jeder durch
        if let Some(fp) = &self.new {
            app.db_reg.vnc_hosts.insert(self.host.clone(), fp.full.clone());
            app.save_reg();
        }
        if let Some(v) = waiting(app, session) {
            v.trust();
        }
        app.sessions.request_focus(session.0);
    }
}

impl DialogView for KeyDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.session.is_some_and(|s| waiting(app, s).is_none()) {
            return false;
        }
        let (title, text, button) = match (&self.old, &self.new) {
            (None, _) => (
                t("Neuer VNC-Server", "New VNC server"),
                t(
                    "Dieser Server ist neu. Fingerabdruck mit dem vergleichen, den der Server selbst anzeigt, und nur bestätigen, wenn er übereinstimmt.",
                    "This server is new. Compare the fingerprint with the one the server itself shows and only confirm if it matches.",
                ),
                t("Fingerabdruck stimmt", "Fingerprint matches"),
            ),
            (Some(_), Some(_)) => (
                t("VNC-Server hat einen anderen Schlüssel", "VNC server has a different key"),
                t(
                    "Der Server weist sich mit einem anderen Schlüssel aus als bisher. Entweder wurde er neu eingerichtet, oder jemand gibt sich für ihn aus und bekäme die Anmeldung. Ohne Erklärung dafür abbrechen.",
                    "The server identifies itself with a different key than before. Either it was set up again, or someone is impersonating it and would get the sign-in. Cancel if there is no explanation.",
                ),
                t("Neuen Schlüssel übernehmen", "Accept new key"),
            ),
            (Some(_), None) => (
                t("VNC-Server weist sich nicht mehr aus", "VNC server no longer identifies itself"),
                t(
                    "Bisher hat sich der Server mit einem Schlüssel ausgewiesen, jetzt nicht mehr. Entweder wurde seine Anmeldeart umgestellt, oder jemand gibt sich für ihn aus und bekäme die Anmeldung. Ohne Erklärung dafür abbrechen. Weitermachen gilt nur für diese Verbindung, der gemerkte Schlüssel bleibt.",
                    "Until now the server identified itself with a key, now it does not. Either its sign-in type was changed, or someone is impersonating it and would get the sign-in. Cancel if there is no explanation. Continuing applies to this connection only, the stored key is kept.",
                ),
                t("Trotzdem verbinden", "Connect anyway"),
            ),
        };
        let warn = self.old.is_some();
        let pal = app.pal;
        let (mut open, mut ok, mut cancel) = (true, false, false);
        let id = egui::Id::unique(("vnc_key_dlg", self.session));
        ui_util::titled(ctx, egui::Window::new(title).id(id).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(460.0).max_width(520.0), if warn { Glyph::Warning } else { Glyph::Shield }, title, Some(&mut open), |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), egui::Sense::hover());
                crate::icons::paint(ui.painter(), r, if warn { Glyph::Warning } else { Glyph::Shield }, pal.dark);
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
            if let Some(old) = &self.old {
                value(ui, t("Bisher:", "Until now:"), old);
            }
            match &self.new {
                Some(fp) => {
                    if warn {
                        value(ui, t("Jetzt:", "Now:"), &fp.full);
                    } else {
                        value(ui, t("Fingerabdruck:", "Fingerprint:"), &fp.full);
                    }
                    value(ui, t("Kurzform, wie andere VNC-Viewer sie anzeigen:", "Short form as shown by other VNC viewers:"), &fp.short);
                }
                None => value(ui, t("Jetzt:", "Now:"), t("kein Schlüssel", "no key")),
            }
            ui.add_space(6.0);
            ui.separator();
            ui_util::footer_row(ui, |ui| {
                let (o, c) = ui_util::main_and_cancel(ui, button, true, t("Abbrechen", "Cancel"));
                ok = o.clicked();
                cancel = c.clicked();
            });
        });
        if ok {
            self.accept(app);
        } else if cancel || !open {
            give_up(app, self.session);
        }
        open && !ok && !cancel
    }
}

/// Benutzername oder Kennwort, soweit sie in den Anmeldedaten fehlen. Gilt nur für diese
/// Verbindung, gespeichert wird nichts.
struct LoginDlg {
    session: Waiting,
    name: String,
    host: String,
    /// Gefragt: Benutzername, Kennwort
    ask: (bool, bool),
    /// Hinterlegtes und Eingegebenes. Ein hinterlegtes Kennwort wird nie angezeigt, auch nicht
    /// verdeckt (Leser-Sperre)
    login: (String, String),
    focus: bool,
}

impl DialogView for LoginDlg {
    fn modal(&self) -> bool {
        false
    }

    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.session.is_some_and(|s| waiting(app, s).is_none()) {
            return false;
        }
        let title = t("Anmeldung am VNC-Server", "Sign in to VNC server");
        let pal = app.pal;
        let (mut open, mut ok, mut cancel) = (true, false, false);
        let id = egui::Id::unique(("vnc_login_dlg", self.session));
        ui_util::titled(ctx, egui::Window::new(title).id(id).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(340.0).max_width(420.0), Glyph::Key, title, Some(&mut open), |ui| {
            ui.label(RichText::new(format!("{} ({})", self.name, self.host)).color(pal.label_blue).size(14.0));
            ui.add_space(4.0);
            let mut enter = false;
            let mut field = |r: egui::Response, ui: &egui::Ui| {
                if std::mem::take(&mut self.focus) {
                    r.request_focus();
                }
                enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            };
            if self.ask.0 {
                caption(ui, t("Benutzername", "User name"));
                let r = ui_util::text_full(ui, &mut self.login.0, true);
                field(r, ui);
            }
            if self.ask.1 {
                caption(ui, t("Kennwort", "Password"));
                let r = ui_util::password_full(ui, &mut self.login.1, true);
                field(r, ui);
            } else {
                ui.label(RichText::new(t("Das Kennwort kommt aus den Anmeldedaten.", "The password comes from the credentials.")).color(pal.text_weak));
            }
            ui.label(RichText::new(t("Gilt nur für diese Verbindung und wird nicht gespeichert.", "Only used for this connection, not saved.")).color(pal.text_weak));
            ui.add_space(8.0);
            let ready = !(self.ask.0 && self.login.0.trim().is_empty() || self.ask.1 && self.login.1.is_empty());
            ui_util::footer_row(ui, |ui| {
                let r = ui_util::button_group(ui, &[(&Glyph::Connect, t("Anmelden", "Sign in"), ready), (&Glyph::Cancel, t("Abbrechen", "Cancel"), true)]);
                let main = ui_util::why(r[0].clone(), ui_util::missing(&[(self.ask.0 && self.login.0.trim().is_empty(), t("Benutzername", "User name")), (self.ask.1 && self.login.1.is_empty(), t("Kennwort", "Password"))]).as_deref());
                ok = ready && (main.clicked() || enter);
                cancel = r[1].clicked();
            });
        });
        if ok {
            if let Some(s) = self.session {
                if let Some(v) = waiting(app, s) {
                    v.send_credentials(self.login.0.trim(), &self.login.1);
                }
                app.sessions.request_focus(s.0);
            }
        } else if cancel || !open {
            give_up(app, self.session);
        }
        open && !ok && !cancel
    }
}

/// Der Server verlangt Benutzer und Kennwort im Klartext. Das Ja gilt nur für diese Verbindung.
struct OpenDlg {
    session: Waiting,
    name: String,
    host: String,
    /// SSH-Server, bis zu dem der Tunnel reicht
    ssh: Option<String>,
}

impl OpenDlg {
    fn accept(&self, app: &mut App) {
        let Some(s) = self.session else { return };
        if let Some(v) = waiting(app, s) {
            v.accept_open();
        }
        app.sessions.request_focus(s.0);
    }
}

impl DialogView for OpenDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.session.is_some_and(|s| waiting(app, s).is_none_or(|v| !matches!(v.question(), Some(Question::Credentials { open: true, .. })))) {
            return false;
        }
        let title = t("Anmeldung ohne Verschlüsselung", "Sign-in without encryption");
        let pal = app.pal;
        let (mut open, mut ok, mut cancel) = (true, false, false);
        let id = egui::Id::unique(("vnc_open_dlg", self.session));
        ui_util::titled(ctx, egui::Window::new(title).id(id).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(460.0).max_width(520.0), Glyph::Warning, title, Some(&mut open), |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), egui::Sense::hover());
                crate::icons::paint(ui.painter(), r, Glyph::Warning, pal.dark);
                ui.vertical(|ui| {
                    ui.label(RichText::new(format!("{} ({})", self.name, self.host)).strong());
                    let text = t(
                        "Dieser VNC-Server nimmt die Anmeldung nur unverschlüsselt an: Benutzername und Kennwort gehen lesbar durchs Netz. Wer dort mitliest, kann sich damit anmelden.",
                        "This VNC server only accepts the sign-in unencrypted: user name and password cross the network in readable form. Anyone listening there can sign in with them.",
                    );
                    ui.add(egui::Label::new(RichText::new(text).color(pal.danger)).wrap());
                });
            });
            ui.add_space(6.0);
            let help = match &self.ssh {
                Some(s) => tf(
                    "Der SSH-Tunnel schützt nur die Strecke bis {}, die Strecke dahinter zum VNC-Server ist offen.",
                    "The SSH tunnel only protects the way to {}, the stretch behind it to the VNC server is in the clear.",
                    &[s],
                ),
                None => t(
                    "Besser: in den Einstellungen der Verbindung einen SSH-Tunnel zum Server einschalten oder am VNC-Server eine andere Anmeldeart wählen.",
                    "Better: switch on an SSH tunnel to the server in the settings of the connection, or choose another sign-in type on the VNC server.",
                )
                .to_string(),
            };
            ui.add(egui::Label::new(help).wrap());
            ui.label(RichText::new(t("Gilt nur für diese Verbindung.", "Applies to this connection only.")).color(pal.text_weak));
            ui.add_space(6.0);
            ui.separator();
            ui_util::footer_row(ui, |ui| {
                let (o, c) = ui_util::main_and_cancel(ui, t("Trotzdem anmelden", "Sign in anyway"), true, t("Abbrechen", "Cancel"));
                ok = o.clicked();
                cancel = c.clicked();
            });
        });
        if ok {
            self.accept(app);
        } else if cancel || !open {
            give_up(app, self.session);
        }
        open && !ok && !cancel
    }
}

/// Frage von ssh, mit dessen eigenem Text: Schlüssel eines neuen Servers, Kennwort, Passphrase,
/// Einmalcode. Abbrechen beendet die Sitzung, "yes" kommt nur von hier.
pub(crate) struct SshDlg {
    pub session: Waiting,
    pub name: String,
    pub host: String,
    pub ask: Ask,
    pub input: zeroize::Zeroizing<String>,
    pub focus: bool,
    /// Fragt ssh für das eingebaute Terminal (sonst für den SSH-Tunnel zum VNC-Server)
    pub terminal: bool,
}

impl SshDlg {
    /// Gilt die Frage noch? Ohne Sitzung (Fotos) immer.
    fn current(&self, app: &mut App) -> bool {
        self.session.is_none_or(|s| ssh_waiting(app, s).is_some_and(|a| a.ssh_ask() == Some(&self.ask)))
    }

    fn answer(&self, app: &mut App) {
        let Some(s) = self.session else { return };
        if let Some(a) = ssh_waiting(app, s).filter(|a| a.ssh_ask().is_some()) {
            a.answer_ssh(if self.ask.kind == AskKind::Secret { &self.input } else { "yes" });
        }
        app.sessions.request_focus(s.0);
    }

    /// Abgebrochen: die Sitzung endet wie mit "Schließen" am Tab
    fn cancel(&self, app: &mut App) {
        if let Some((id, _)) = self.session.filter(|s| ssh_waiting(app, *s).is_some_and(|a| a.ssh_ask().is_some())) {
            close_session_tab(app, id);
        }
    }
}

impl DialogView for SshDlg {
    fn modal(&self) -> bool {
        false
    }

    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if !self.current(app) {
            return false;
        }
        let (title, hint, button) = match self.ask.kind {
            AskKind::HostKey => (
                t("Neuer SSH-Server", "New SSH server"),
                t(
                    "Dieser SSH-Server ist auf diesem PC noch nicht bekannt. Fingerabdruck mit dem vergleichen, den der Server selbst anzeigt, und nur bestätigen, wenn er übereinstimmt. Er wird dann in der known_hosts dieses Windows-Benutzers gemerkt.",
                    "This SSH server is not known on this PC yet. Compare the fingerprint with the one the server itself shows and only confirm if it matches. It is then stored in the known_hosts of this Windows user.",
                ),
                t("Fingerabdruck stimmt", "Fingerprint matches"),
            ),
            AskKind::Confirm if self.terminal => (t("Rückfrage des SSH-Servers", "Question from the SSH server"), t("ssh fragt nach:", "ssh asks:"), t("Ja", "Yes")),
            AskKind::Confirm => (t("Rückfrage des SSH-Tunnels", "Question from the SSH tunnel"), t("ssh fragt nach:", "ssh asks:"), t("Ja", "Yes")),
            AskKind::Secret => (
                t("Anmeldung am SSH-Server", "Sign in to SSH server"),
                if self.terminal {
                    t("Der SSH-Server fragt nach:", "The SSH server asks for:")
                } else {
                    t("Der SSH-Tunnel zum VNC-Server fragt nach:", "The SSH tunnel to the VNC server asks for:")
                },
                t("Anmelden", "Sign in"),
            ),
        };
        let secret = self.ask.kind == AskKind::Secret;
        let pal = app.pal;
        let (mut open, mut ok, mut cancel) = (true, false, false);
        let id = egui::Id::unique(("vnc_ssh_dlg", self.session));
        let width = if secret { (380.0, 460.0) } else { (500.0, 580.0) };
        ui_util::titled(ctx, egui::Window::new(title).id(id).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(width.0).max_width(width.1), match self.ask.kind {
            AskKind::HostKey => Glyph::Shield,
            AskKind::Confirm => Glyph::Help,
            AskKind::Secret => Glyph::Key,
        }, title, Some(&mut open), |ui| {
            let server = format!("{} (SSH: {})", self.name, self.host);
            let text = |ui: &mut egui::Ui| {
                ui.add(egui::Label::new(RichText::new(&self.ask.text).monospace().size(11.5)).wrap());
            };
            let mut enter = false;
            if secret {
                ui.label(RichText::new(server).color(pal.label_blue).size(14.0));
                ui.add_space(4.0);
                ui.label(hint);
                egui::ScrollArea::vertical().max_height(200.0).show(ui, text);
                if self.ask.again {
                    ui.label(RichText::new(t("Das war nicht richtig, bitte noch einmal.", "That was not correct, please try again.")).color(pal.danger));
                }
                ui.add_space(4.0);
                let r = ui_util::password_full(ui, &mut self.input, true);
                if std::mem::take(&mut self.focus) {
                    r.request_focus();
                }
                enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.label(RichText::new(t("Gilt nur für diese Verbindung und wird nicht gespeichert.", "Only used for this connection, not saved.")).color(pal.text_weak));
            } else {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), egui::Sense::hover());
                    crate::icons::paint(ui.painter(), r, Glyph::Shield, pal.dark);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(server).strong());
                        ui.add(egui::Label::new(hint).wrap());
                    });
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(260.0).show(ui, text);
            }
            ui.add_space(6.0);
            ui.separator();
            // Auch leer: manche Server fragen etwa "Enter für Push", und ein Kennwort darf leer sein
            ui_util::footer_row(ui, |ui| {
                let (o, c) = ui_util::main_and_cancel(ui, button, true, t("Abbrechen", "Cancel"));
                ok = o.clicked() || enter;
                cancel = c.clicked();
            });
        });
        if ok {
            self.answer(app);
        } else if cancel || !open {
            self.cancel(app);
        }
        open && !ok && !cancel
    }
}

/// Fotos (`REMOTEJECT_DIALOG=vncfingerprint|vncchanged|vncunverified|vnclogin|vncopenlogin|vncsshkey|vncsshlogin`),
/// ohne Sitzung.
pub fn demo(app: &mut App, what: &str) {
    let fp = |seed: u8| Fingerprint { full: format!("SHA256:{}", (0..32u8).map(|i| format!("{:02X}", i.wrapping_mul(37).wrapping_add(seed))).collect::<Vec<_>>().join(":")), short: (0..8u8).map(|i| format!("{:02x}", i.wrapping_mul(29).wrapping_add(seed))).collect::<Vec<_>>().join("-") };
    let (name, host) = ("Linux-Server".to_string(), "linux01.example.invalid:5900".to_string());
    let old = (what != "vncfingerprint").then(|| fp(11).full);
    let new = (what != "vncunverified").then(|| fp(if what == "vncchanged" { 90 } else { 11 }));
    match what {
        "vncsshkey" | "vncsshlogin" => {
            let host = "linux01.example.invalid".to_string();
            let ask = if what == "vncsshkey" {
                let text = "The authenticity of host 'linux01.example.invalid (192.0.2.10)' can't be established.\nED25519 key fingerprint is SHA256:z/fSv0Z0RZS+Lccbc6ZoOWwt/fbj1VFJGSBKQbo4icE.\nThis key is not known by any other names.\nAre you sure you want to continue connecting (yes/no/[fingerprint])?";
                Ask { kind: AskKind::HostKey, text: text.into(), again: false }
            } else {
                Ask { kind: AskKind::Secret, text: "admin@linux01.example.invalid's password:".into(), again: true }
            };
            app.open_dialog(Box::new(SshDlg { session: None, name, host, ask, input: Default::default(), focus: true, terminal: false }))
        }
        "vncopenlogin" => app.open_dialog(Box::new(OpenDlg { session: None, name, host, ssh: None })),
        "vnclogin" => app.open_dialog(Box::new(LoginDlg { session: None, name, host, ask: (true, true), login: Default::default(), focus: true })),
        _ => app.open_dialog(Box::new(KeyDlg { session: None, name, host, old, new })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use crate::session::SessState;

    fn fp() -> Fingerprint {
        Fingerprint { full: "SHA256:AA".into(), short: "aa".into() }
    }

    #[test]
    fn next_step_for_each_question() {
        let none = (String::new(), String::new());
        let full = ("root".to_string(), "pw".to_string());
        let key = Question::Key(fp());
        let cred = |user| Question::Credentials { user, password: true, open: false };
        // Erst der Schlüssel, dann die Warnung vor Klartext, dann die Anmeldung
        let open = Question::Credentials { user: true, password: true, open: true };
        assert_eq!(next(&open, true, None, &full), Next::AskOpen);
        assert_eq!(next(&open, false, Some("SHA256:AA"), &full), Next::AskKey { old: Some("SHA256:AA".into()), new: None });
        let known = Some("SHA256:AA");
        assert_eq!(next(&key, false, known, &none), Next::Trust);
        assert_eq!(next(&key, false, None, &none), Next::AskKey { old: None, new: Some(fp()) });
        assert_eq!(next(&key, false, Some("SHA256:BB"), &full), Next::AskKey { old: Some("SHA256:BB".into()), new: Some(fp()) });
        // Nie ausgewiesen: kein Thema. Früher schon: warnen, auch ohne Anmeldung
        assert_eq!(next(&cred(false), false, None, &full), Next::Trust);
        for q in [cred(false), Question::Unverified] {
            assert_eq!(next(&q, false, known, &full), Next::AskKey { old: known.map(Into::into), new: None });
        }
        // Der Tunnel fragt immer den Benutzer, auch wenn eine Anmeldung hinterlegt ist
        let ssh = Ask { kind: AskKind::HostKey, text: "neu".into(), again: false };
        assert_eq!(next(&Question::Ssh(ssh.clone()), false, known, &full), Next::AskSsh(ssh));
        assert_eq!(next(&cred(true), true, known, &full), Next::Send);
        assert_eq!(next(&cred(false), true, None, &(String::new(), "pw".into())), Next::Send, "ohne Benutzer, wenn keiner verlangt ist");
        assert_eq!(next(&cred(true), true, None, &(String::new(), "pw".into())), Next::AskLogin { user: true, password: false });
        assert_eq!(next(&cred(false), true, None, &none), Next::AskLogin { user: false, password: true });
    }

    /// Programm mit einer VNC-Sitzung (eingebaut) zu `srv1:5900` im aktiven Tab, ohne Ansicht.
    fn app_with_session(tag: &str, password: &str) -> (std::sync::MutexGuard<'static, ()>, App, u64) {
        let (g, mut app) = crate::testutil::demo_app(tag, None);
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Vnc);
        c.name = "vnc".into();
        c.target = "srv1".into();
        app.save_conn(c.clone());
        let mut cr = Credential::new(Protocol::Vnc, false);
        cr.password = password.into();
        app.connect(&c.id, Some(cr));
        let Some(Tab::Session { id }) = app.tabs.last() else { panic!("Tab erwartet") };
        let id = *id;
        (g, app, id)
    }

    fn page(app: &mut App, id: u64, json: &str) {
        app.sessions.vnc_mut(id).expect("Sitzung").page(json);
        app.tick_sessions();
    }

    fn sent(app: &mut App, id: u64) -> Vec<String> {
        app.sessions.vnc_mut(id).unwrap().sent.clone()
    }

    /// Einige Bilder der Dialoge (übernehmen, ausmessen, zeigen); gibt die Beschriftungen zurück.
    fn dialogs(app: &mut App) -> Vec<String> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let mut nodes = Vec::new();
        for _ in 0..4 {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| app.run_dialogs(&ui.ctx().clone()));
            out.textures_delta.clear();
            nodes = out.platform_output.accesskit_update.map(|u| u.nodes).unwrap_or_default();
        }
        nodes.iter().flat_map(|(_, n)| [n.label().map(String::from), n.value().map(String::from)]).flatten().collect()
    }

    /// Eine Frage von ssh lässt sich auch leer beantworten ("Enter für Push", leeres Kennwort)
    #[test]
    fn ssh_question_takes_an_empty_answer() {
        let (_g, mut app) = crate::testutil::demo_app("vnc-ssh-empty", None);
        demo(&mut app, "vncsshlogin");
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let mut nodes = Vec::new();
        for _ in 0..4 {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| app.run_dialogs(&ui.ctx().clone()));
            out.textures_delta.clear();
            nodes = out.platform_output.accesskit_update.map(|u| u.nodes).unwrap_or_default();
        }
        let ok = nodes.iter().find(|(_, n)| n.label() == Some(t("Anmelden", "Sign in"))).expect("Knopf");
        assert!(!ok.1.is_disabled());
    }

    /// Erstes Mal: Dialog, vorher geht nichts an die Seite. Bestätigt wird gemerkt, beim nächsten
    /// Mal fragt niemand mehr.
    #[test]
    fn first_key_is_confirmed_once_and_kept() {
        let (_g, mut app, id) = app_with_session("vnc-key", "pw");
        page(&mut app, id, r#"{"t":"verify","key":"YWJj"}"#);
        app.tick_sessions();
        assert_eq!(app.new_dialogs.len(), 1, "genau ein Dialog");
        assert!(sent(&mut app, id).is_empty(), "wartet auf die Antwort");
        let Some(Question::Key(fp)) = app.sessions.vnc_mut(id).unwrap().question().cloned() else { panic!() };
        assert!(dialogs(&mut app).iter().any(|l| l.contains(&fp.short)), "Kurzform sichtbar");
        let serial = app.sessions.vnc_mut(id).unwrap().serial;
        KeyDlg { session: Some((id, serial)), name: String::new(), host: "srv1:5900".into(), old: None, new: Some(fp.clone()) }.accept(&mut app);
        assert_eq!(sent(&mut app, id), ["approve()"]);
        assert_eq!(app.db_reg.vnc_hosts.get("srv1:5900"), Some(&fp.full));
        dialogs(&mut app);
        assert!(app.dialogs.is_empty(), "Dialog schließt sich mit der Frage");

        app.sessions.vnc_reconnect(id);
        page(&mut app, id, r#"{"t":"verify","key":"YWJj"}"#);
        assert!(app.new_dialogs.is_empty() && app.dialogs.is_empty());
        assert_eq!(sent(&mut app, id), ["approve()"], "bekannt: ohne Rückfrage");
    }

    /// Anderer Schlüssel: Warnung mit beiden Werten; Abbrechen beendet die Sitzung, der gemerkte
    /// Wert bleibt.
    #[test]
    fn changed_key_warns_and_cancel_ends_the_session() {
        let (_g, mut app, id) = app_with_session("vnc-changed", "pw");
        app.db_reg.vnc_hosts.insert("srv1:5900".into(), "SHA256:ALT".into());
        page(&mut app, id, r#"{"t":"verify","key":"YWJj"}"#);
        let seen = dialogs(&mut app);
        assert!(seen.iter().any(|l| l.contains("SHA256:ALT")) && seen.iter().any(|l| l.contains("SHA256:BA:78")), "{seen:?}");
        let serial = app.sessions.vnc_mut(id).unwrap().serial;
        give_up(&mut app, Some((id, serial)));
        app.tick_sessions();
        assert!(app.sessions.get(id).is_none() && app.tabs.is_empty());
        assert_eq!(app.db_reg.vnc_hosts.get("srv1:5900").map(String::as_str), Some("SHA256:ALT"));
    }

    /// Ein Server, der sich sonst ausweist, bekommt ohne Ausweis das Kennwort nicht einfach so.
    #[test]
    fn password_is_held_back_without_expected_key() {
        let (_g, mut app, id) = app_with_session("vnc-noid", "pw");
        app.db_reg.vnc_hosts.insert("srv1:5900".into(), "SHA256:ALT".into());
        page(&mut app, id, r#"{"t":"credentials","types":["password"],"scheme":2}"#);
        assert!(sent(&mut app, id).is_empty() && app.new_dialogs.len() == 1);
        let serial = app.sessions.vnc_mut(id).unwrap().serial;
        KeyDlg { session: Some((id, serial)), name: String::new(), host: "srv1:5900".into(), old: None, new: None }.accept(&mut app);
        app.tick_sessions();
        assert_eq!(sent(&mut app, id), [r#"credentials("","pw")"#]);
        assert_eq!(app.db_reg.vnc_hosts.get("srv1:5900").map(String::as_str), Some("SHA256:ALT"), "gilt nur für diese Verbindung");
    }

    /// Automatisches Wiederverbinden hört auf, wenn ein weiterer Versuch nichts ändert: Absage des
    /// Servers (mit Meldung) und Abbruch durch den Benutzer (ohne).
    #[test]
    fn reconnect_stops_where_retrying_is_pointless() {
        let (_g, mut app, id) = app_with_session("vnc-retry", "pw");
        let conn = app.sessions.get(id).unwrap().spec.conn_id.clone();
        app.close_tab(0);
        app.tick_sessions();
        let start = |app: &mut App| {
            app.new_dialogs.clear();
            app.toggle_reconnect(&conn, true);
            app.connect(&conn, None);
            let Some(Tab::Session { id }) = app.tabs.last() else { panic!() };
            *id
        };
        for refusal in [
            r#"{"t":"security","reason":"Authentication failed"}"#,
            r#"{"t":"disconnect","clean":false,"why":"Failed when connecting: Unsupported security types (types: 19)"}"#,
        ] {
            let id = start(&mut app);
            app.sessions.vnc_mut(id).unwrap().page(refusal);
            page(&mut app, id, r#"{"t":"disconnect","clean":false,"why":""}"#);
            assert!(app.reconnect_ids.is_empty() && app.new_dialogs.len() == 1, "{refusal}");
        }
        let id = start(&mut app);
        app.db_reg.vnc_hosts.insert("srv1:5900".into(), "SHA256:ALT".into());
        page(&mut app, id, r#"{"t":"verify","key":"YWJj"}"#);
        app.new_dialogs.clear();
        let serial = app.sessions.vnc_mut(id).unwrap().serial;
        give_up(&mut app, Some((id, serial)));
        app.tick_sessions();
        assert!(app.reconnect_ids.is_empty() && app.new_dialogs.is_empty(), "abgebrochen: still und kein neuer Versuch");
        let id = start(&mut app);
        page(&mut app, id, r#"{"t":"disconnect","clean":false,"why":"Failed when connecting: Connection closed (code: 1000)"}"#);
        assert!(!app.reconnect_ids.is_empty() && app.new_dialogs.is_empty(), "Netzfehler: still weiter");
    }

    /// Hinterlegtes Kennwort ohne Rückfrage, fehlendes über den Dialog; Sperren schließt ihn,
    /// danach kommt er wieder.
    #[test]
    fn login_from_credentials_or_dialog() {
        let (_g, mut app, id) = app_with_session("vnc-login", "pw");
        page(&mut app, id, r#"{"t":"credentials","types":["password"],"scheme":2}"#);
        assert_eq!(sent(&mut app, id), [r#"credentials("","pw")"#]);
        assert!(app.new_dialogs.is_empty());
        drop(app);
        drop(_g);

        let (_g, mut app, id) = app_with_session("vnc-login2", "");
        page(&mut app, id, r#"{"t":"credentials","types":["username","password"],"scheme":6}"#);
        let seen = dialogs(&mut app);
        assert!(seen.iter().any(|l| l == "Benutzername") && seen.iter().any(|l| l == "Kennwort"), "{seen:?}");
        app.lock();
        app.tick_sessions();
        assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty(), "gesperrt fragt nichts");
        app.locked = false;
        app.tick_sessions();
        assert_eq!(app.new_dialogs.len(), 1, "nach dem Entsperren wieder");
    }

    /// Frage des SSH-Tunnels: Dialog mit dem Text von ssh, ohne Antwort geht nichts weiter. Sperren
    /// schließt ihn, danach kommt er wieder; Abbrechen beendet die Sitzung ohne Antwort.
    #[test]
    fn ssh_questions_need_the_user() {
        let (_g, mut app, id) = app_with_session("vnc-ssh", "pw");
        app.sessions.vnc_mut(id).unwrap().settings_mut().ssh_tunnel = true;
        let host_key = Ask { kind: AskKind::HostKey, text: "The authenticity of host 'srv1' SHA256:NEU".into(), again: false };
        let rx = app.sessions.vnc_mut(id).unwrap().ssh_asks(host_key.clone());
        app.tick_sessions();
        app.tick_sessions();
        assert_eq!(app.new_dialogs.len(), 1, "genau ein Dialog");
        let seen = dialogs(&mut app);
        assert!(seen.iter().any(|l| l.contains("SHA256:NEU")) && seen.iter().any(|l| l.contains("(SSH: srv1)")), "{seen:?}");
        assert!(rx.try_recv().is_err() && sent(&mut app, id).is_empty() && !app.sessions.vnc_mut(id).unwrap().trusted());
        app.lock();
        app.tick_sessions();
        assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty());
        app.locked = false;
        app.tick_sessions();
        assert_eq!(app.new_dialogs.len(), 1, "nach dem Entsperren wieder");
        let serial = app.sessions.vnc_mut(id).unwrap().serial;
        let dlg = |ask: &Ask, input: &str| SshDlg { session: Some((id, serial)), name: String::new(), host: String::new(), ask: ask.clone(), input: input.to_string().into(), focus: false, terminal: false };
        dlg(&host_key, "").answer(&mut app);
        assert_eq!(rx.recv().unwrap().as_str(), "yes");
        dialogs(&mut app);
        assert!(app.dialogs.is_empty(), "Dialog schließt sich mit der Frage");

        let pw = Ask { kind: AskKind::Secret, text: "tester@srv1's password:".into(), again: true };
        let rx = app.sessions.vnc_mut(id).unwrap().ssh_asks(pw.clone());
        app.tick_sessions();
        let seen = dialogs(&mut app);
        assert!(seen.iter().any(|l| l.contains("tester@srv1")) && seen.iter().any(|l| l.contains("nicht richtig")), "{seen:?}");
        dlg(&pw, "neu").answer(&mut app);
        assert_eq!(rx.recv().unwrap().as_str(), "neu");

        let rx = app.sessions.vnc_mut(id).unwrap().ssh_asks(host_key);
        app.tick_sessions();
        dlg(&Ask { kind: AskKind::HostKey, text: "The authenticity of host 'srv1' SHA256:NEU".into(), again: false }, "").cancel(&mut app);
        app.tick_sessions();
        assert!(rx.recv().is_err(), "abgelehnt");
        assert!(app.sessions.get(id).is_none() && app.tabs.is_empty() && app.db_reg.vnc_hosts.is_empty());
    }

    /// Verlangt der Server Benutzer und Kennwort im Klartext (VeNCrypt Plain 256, Tight-Unix-Logon 129)
    /// oder ist die Art unbekannt, geht das hinterlegte Kennwort nie still hinaus. Durch einen Tunnel
    /// schon, wenn er bis zum VNC-Server selbst reicht.
    #[test]
    fn plain_sign_in_is_never_silent() {
        let (_g, mut app, first) = app_with_session("vnc-plain", "pw");
        let conn = app.sessions.get(first).unwrap().spec.conn_id.clone();
        let ask = |scheme: &str| format!(r#"{{"t":"credentials","types":["username","password"]{scheme}}}"#);
        let mut id = first;
        for (scheme, ssh, want) in [
            (r#","scheme":256"#, None, true),
            (r#","scheme":129"#, None, true),
            (r#","scheme":-1"#, None, true),
            (r#","scheme":null"#, None, true),
            ("", None, true),
            (r#","scheme":256"#, Some("sprung"), true),
            (r#","scheme":256"#, Some(""), false),
            (r#","scheme":6"#, None, false),
            (r#","scheme":30"#, None, false),
            (r#","scheme":113"#, None, false),
        ] {
            let what = format!("{scheme} {ssh:?}");
            let spec = &mut app.sessions.get_mut(id).unwrap().spec;
            (spec.username, spec.password) = ("tester".into(), "pw".into());
            let v = app.sessions.vnc_mut(id).unwrap();
            if let Some(h) = ssh {
                v.settings_mut().ssh_tunnel = true;
                v.settings_mut().ssh_host = h.into();
            }
            page(&mut app, id, &ask(scheme));
            app.tick_sessions();
            if want {
                assert!(sent(&mut app, id).is_empty(), "{what}: still geschickt");
                assert_eq!(app.new_dialogs.len(), 1, "{what}");
                let seen = dialogs(&mut app);
                assert!(seen.iter().any(|l| l.contains("lesbar")) && seen.iter().any(|l| l.contains("Strecke bis sprung")) == ssh.is_some(), "{seen:?}");
                let serial = app.sessions.vnc_mut(id).unwrap().serial;
                OpenDlg { session: Some((id, serial)), name: String::new(), host: String::new(), ssh: None }.accept(&mut app);
                app.tick_sessions();
                assert_eq!(sent(&mut app, id), [r#"credentials("tester","pw")"#], "{what}: nach dem Ja");
                dialogs(&mut app);
                assert!(app.dialogs.is_empty(), "{what}: Dialog zu");
                // Beim nächsten Versuch wieder fragen
                app.sessions.vnc_reconnect(id);
                page(&mut app, id, &ask(scheme));
                assert!(sent(&mut app, id).is_empty() && app.new_dialogs.len() == 1, "{what}: wieder gefragt");
            } else {
                assert_eq!(sent(&mut app, id), [r#"credentials("tester","pw")"#], "{what}");
                assert!(app.new_dialogs.is_empty(), "{what}");
            }
            app.new_dialogs.clear();
            app.close_tab(0);
            app.tick_sessions();
            app.connect(&conn, None);
            let Some(Tab::Session { id: x }) = app.tabs.last() else { panic!() };
            id = *x;
        }
    }

    /// Leser: ein hinterlegtes Kennwort wird benutzt, steht aber in keinem Dialog.
    #[test]
    fn reader_never_sees_the_stored_password() {
        let (_g, mut app, id) = app_with_session("vnc-reader", "streng-geheim");
        app.sessions.get_mut(id).unwrap().spec.may_reveal = false;
        page(&mut app, id, r#"{"t":"credentials","types":["username","password"],"scheme":6}"#);
        let seen = dialogs(&mut app);
        assert!(seen.iter().any(|l| l == "Benutzername") && !seen.iter().any(|l| l == "Kennwort"), "{seen:?}");
        assert!(!seen.iter().any(|l| l.contains("streng-geheim")));
    }

    /// Verbunden erst mit dem Ereignis der Seite; ein Fehler schließt den Tab und meldet sich, ein
    /// automatischer Versuch scheitert still und läuft weiter.
    #[test]
    fn session_follows_the_page() {
        let (_g, mut app, id) = app_with_session("vnc-sess", "pw");
        page(&mut app, id, r#"{"t":"ready"}"#);
        let s = app.sessions.get(id).unwrap();
        assert_eq!((s.state, s.has_view(), s.is_web()), (SessState::Starting, false, false));
        page(&mut app, id, r#"{"t":"connect"}"#);
        let s = app.sessions.get(id).unwrap();
        assert_eq!((s.state, s.has_view(), s.connected_at.is_some()), (SessState::Connected, true, true));
        let conn = s.spec.conn_id.clone();
        page(&mut app, id, r#"{"t":"disconnect","clean":false,"why":""}"#);
        assert!(app.sessions.get(id).is_none() && app.tabs.is_empty());
        assert_eq!(app.new_dialogs.len(), 1, "Grund als Meldung");
        app.new_dialogs.clear();

        app.toggle_reconnect(&conn, true);
        app.connect(&conn, None);
        let Some(Tab::Session { id }) = app.tabs.last() else { panic!() };
        let id = *id;
        page(&mut app, id, r#"{"t":"disconnect","clean":false,"why":""}"#);
        assert!(app.new_dialogs.is_empty(), "automatischer Versuch meldet sich nur im Logbuch");
        assert!(!app.reconnect_ids.is_empty(), "und wird wiederholt");
        app.connect(&conn, None);
        let Some(Tab::Session { id }) = app.tabs.last() else { panic!() };
        let id = *id;
        page(&mut app, id, r#"{"t":"connect"}"#);
        assert!(app.reconnect_ids.is_empty(), "verbunden: erledigt");
        app.close_tab(0);
        app.tick_sessions();
        assert!(app.sessions.list.is_empty() && app.tabs.is_empty() && app.new_dialogs.is_empty());
    }
}
