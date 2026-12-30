//! Sitzungen eines Terminalservers (Anzeigen > Sitzungen): Liste mit Kontextmenü
//! (Abmelden, Trennen, Nachricht senden, Spiegeln, Remoteunterstützung, Prozesse). Alle WTS-Aufrufe laufen im Hintergrund.
//! Ergebnisse tragen den Stand (`WtsTab::stand`), für den sie geholt wurden: nach einem Wechsel des
//! Servers wirkt nichts mehr, was noch vom alten kommt.

use super::logbook::{columns, head_cell, sort_view, table, text_cell};
use crate::app::{App, TabView};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::model::Protocol;
use crate::ui_util;
use crate::wts::{fmt_duration, WtsCred, WtsSession};
use chrono::{DateTime, Local};
use egui::{Align, Layout, Stroke};
use std::sync::mpsc::{channel, Receiver, Sender};

enum Msg {
    Sessions(Result<Vec<WtsSession>, String>),
    /// Prozesse der Sitzung (`None`: alle), die beim Laden offen war
    Procs(Option<u32>, Result<Vec<(u32, String, u32)>, String>),
    /// Aktion fertig: Text für Log/Status, Ergebnis, danach neu laden?
    Done(String, Result<(), String>, bool),
}

/// Ergebnis samt Stand und Server, für den es geholt wurde
struct Reply {
    stand: u64,
    server: String,
    msg: Msg,
}

struct ProcView {
    /// `None` = alle Prozesse
    session: Option<u32>,
    title: String,
    list: Vec<(u32, String, u32)>,
    selected: Option<u32>,
    loading: bool,
    error: Option<String>,
}

struct MsgWindow {
    session: WtsSession,
    title: String,
    text: String,
}

pub struct WtsTab {
    pub server: String,
    input: String,
    sessions: Vec<WtsSession>,
    view: Vec<usize>,
    sort_col: Option<usize>,
    sort_asc: bool,
    selected: Option<u32>,
    loading: bool,
    error: Option<String>,
    started: bool,
    cred: Option<WtsCred>,
    /// Zählt mit jedem Wechsel des Servers hoch
    stand: u64,
    tx: Sender<Reply>,
    rx: Receiver<Reply>,
    /// Sitzung, auf die das offene Kontextmenü zeigt: lädt die Liste währenddessen neu, steht in
    /// derselben Zeile schon eine andere
    menu: Option<WtsSession>,
    procs: Option<ProcView>,
    msg: Option<MsgWindow>,
}

fn fmt_time(d: &Option<DateTime<Local>>) -> String {
    d.map(|d| d.format(&crate::i18n::date_time_format("%H:%M:%S")).to_string()).unwrap_or_default()
}

impl WtsTab {
    pub fn new(server: &str) -> Self {
        let (tx, rx) = channel();
        let server = crate::target::host_of(server);
        Self {
            input: server.clone(),
            server,
            sessions: Vec::new(),
            view: Vec::new(),
            sort_col: None,
            sort_asc: true,
            selected: None,
            loading: false,
            error: None,
            started: false,
            cred: None,
            stand: 0,
            tx,
            rx,
            menu: None,
            procs: None,
            msg: None,
        }
    }

    /// Anmeldedaten der Verbindung, deren Ziel der Server ist, mit oder ohne Port.
    /// RDP geht vor; die Anmeldung einer Webseite auf demselben Host ist keine für Windows.
    fn find_cred(&self, app: &App) -> Option<WtsCred> {
        let of = |rdp: bool| {
            app.conns
                .iter()
                .filter(|c| !c.deleted && (c.protocol == Protocol::Rdp) == rdp && !matches!(c.protocol, Protocol::Web | Protocol::ExtApp))
                .filter(|c| crate::target::host_of(&c.target).eq_ignore_ascii_case(&self.server))
                .find_map(|c| app.effective_credential(c))
        };
        let cr = of(true).or_else(|| of(false))?;
        Some(WtsCred { user: cr.username, domain: cr.domain, password: cr.password })
    }

    /// Auf einen anderen Server umstellen: Zeilen, Prozesse, Nachricht und Menü des alten gehen weg,
    /// was er noch schickt, verwirft `poll`.
    fn set_server(&mut self, app: &App, server: String) {
        self.server = server;
        self.stand += 1;
        self.cred = self.find_cred(app);
        self.sessions.clear();
        self.view.clear();
        self.error = None;
        self.loading = false;
        self.selected = None;
        self.procs = None;
        self.msg = None;
        self.menu = None;
    }

    /// Auftrag für den jetzigen Server, auch wenn er erst nach einer Rückfrage läuft: `f` im
    /// Hintergrund ausführen (mit den Anmeldedaten) und das Ergebnis zurückschicken.
    fn job(&self, ctx: &egui::Context, f: impl FnOnce(&str) -> Msg + Send + 'static) -> impl FnOnce() + 'static {
        let (tx, ctx, cred) = (self.tx.clone(), ctx.clone(), self.cred.clone());
        let (stand, server) = (self.stand, self.server.clone());
        move || {
            std::thread::spawn(move || {
                let msg = crate::wts::as_user(cred.as_ref(), || f(&server));
                let _ = tx.send(Reply { stand, server, msg });
                ctx.request_repaint();
            });
        }
    }

    fn spawn(&self, ctx: &egui::Context, f: impl FnOnce(&str) -> Msg + Send + 'static) {
        self.job(ctx, f)()
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        if self.server.is_empty() {
            return;
        }
        self.loading = true;
        self.spawn(ctx, |s| Msg::Sessions(crate::wts::list_sessions(s)));
    }

    fn load_procs(&mut self, ctx: &egui::Context) {
        let Some(p) = self.procs.as_mut() else { return };
        p.loading = true;
        p.error = None;
        let sess = p.session;
        self.spawn(ctx, move |s| Msg::Procs(sess, crate::wts::processes_checked(s, sess)));
    }

    fn apply_sort(&mut self) {
        let asc = self.sort_asc;
        let tm = |d: &Option<DateTime<Local>>| d.map(|d| d.format("%Y%m%d%H%M%S").to_string()).unwrap_or_default();
        let num = |v: i64| format!("{v:020}");
        self.view = (0..self.sessions.len()).collect();
        let rows = &self.sessions;
        let v = &mut self.view;
        match self.sort_col {
            Some(0) => sort_view(rows, v, asc, |s| s.user.clone()),
            Some(1) => sort_view(rows, v, asc, |s| s.client_ip.clone()),
            Some(2) => sort_view(rows, v, asc, |s| s.client_name.clone()),
            Some(3) => sort_view(rows, v, asc, |s| tm(&s.connect_time)),
            Some(4) => sort_view(rows, v, asc, |s| s.state_text().to_string()),
            Some(5) => sort_view(rows, v, asc, |s| tm(&s.disconnect_time)),
            Some(6) => sort_view(rows, v, asc, |s| s.domain.clone()),
            Some(7) => sort_view(rows, v, asc, |s| num(s.idle.unwrap_or(-1))),
            Some(8) => sort_view(rows, v, asc, |s| tm(&s.last_input_time)),
            Some(9) => sort_view(rows, v, asc, |s| tm(&s.logon_time)),
            Some(10) => sort_view(rows, v, asc, |s| num(s.id as i64)),
            _ => {}
        }
    }

    fn poll(&mut self, app: &mut App, ctx: &egui::Context) {
        while let Ok(Reply { stand, server, msg }) = self.rx.try_recv() {
            let current = stand == self.stand;
            match msg {
                Msg::Sessions(_) | Msg::Procs(..) if !current => {}
                Msg::Sessions(r) => {
                    self.loading = false;
                    match r {
                        Ok(list) => {
                            self.sessions = list;
                            self.error = None;
                            if let Some(id) = self.selected {
                                if !self.sessions.iter().any(|s| s.id == id) {
                                    self.selected = None;
                                }
                            }
                        }
                        Err(e) => {
                            self.sessions.clear();
                            self.error = Some(e.clone());
                            app.log("Error", &format!("{} [{}]: {e}", t("Sitzungen", "Sessions"), self.server), "Remoteject.Sessions.List");
                        }
                    }
                    self.apply_sort();
                }
                Msg::Procs(of, r) => {
                    if let Some(p) = self.procs.as_mut().filter(|p| p.session == of) {
                        p.loading = false;
                        match r {
                            Ok(l) => {
                                p.list = l;
                                if let Some(pid) = p.selected {
                                    if !p.list.iter().any(|x| x.0 == pid) {
                                        p.selected = None;
                                    }
                                }
                            }
                            Err(e) => {
                                p.list.clear();
                                p.error = Some(e);
                            }
                        }
                    }
                }
                Msg::Done(what, r, reload) => match r {
                    Ok(()) => {
                        app.log("Info", &format!("{what} [{server}]"), "Remoteject.Sessions");
                        if reload && current {
                            if self.procs.is_some() {
                                self.load_procs(ctx);
                            } else {
                                self.refresh(ctx);
                            }
                        }
                    }
                    Err(e) => {
                        app.log("Error", &format!("{what} [{server}]: {e}"), "Remoteject.Sessions");
                        app.error(t("Sitzungen", "Sessions"), &format!("{what} [{server}]\n{e}"));
                    }
                },
            }
        }
    }

    fn logoff(&mut self, app: &mut App, ctx: &egui::Context, s: WtsSession) {
        let user = s.user.clone();
        let run = self.job(ctx, move |server| {
            let r = crate::wts::still_same(server, &s).and_then(|_| crate::wts::logoff(server, s.id));
            Msg::Done(format!("{} -> {}", t("Abgemeldet", "Logged off"), s.user), r, true)
        });
        if app.cfg_bool("WarnLogoff") {
            app.ask(t("Abmelden", "Log off"), &tf("Benutzer \"{}\" von {} abmelden?", "Log off user \"{}\" from {}?", &[&user, &self.server]), Box::new(move |_app: &mut App| run()));
        } else {
            run();
        }
    }

    fn sessions_ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        let pal = app.pal;
        let h = ui.available_height() - 26.0;
        let cols = columns(ui.available_width(), &[1.2, 1.0, 1.0, 1.3, 0.8, 1.3, 0.9, 0.9, 1.3, 1.3, 0.7]);
        let heads = [
            t("Benutzername", "User name"),
            "Client-IP",
            t("Client-Name", "Client name"),
            t("Verbindungszeitpunkt", "Connect time"),
            t("Status", "Status"),
            t("Getrennt seit", "Disconnected since"),
            "Domain",
            t("Inaktivität", "Idle time"),
            t("Letzte Eingabe", "Last input"),
            t("Loginzeitpunkt", "Logon time"),
            "Session-ID",
        ];
        #[derive(Clone)]
        enum Act {
            Refresh,
            Logoff(WtsSession),
            Disconnect(WtsSession),
            Message(WtsSession),
            AllProcs,
            UserProcs(WtsSession),
            Shadow(u32, crate::wts::Shadow),
            OfferRa(WtsSession),
        }
        let mut act: Option<Act> = None;
        let mut clicked_head: Option<usize> = None;
        let mut clicked_row: Option<u32> = None;
        let sel = self.selected;
        let mut menu = self.menu.take();
        egui::Frame::new().fill(pal.grid_bg).stroke(Stroke::new(1.0, pal.grid_line)).show(ui, |ui| {
            table(ui, "wts_table", cols, h)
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
                        let s = &self.sessions[self.view[row.index()]];
                        row.set_selected(sel == Some(s.id));
                        let disc = s.state == crate::wts::ST_DISCONNECTED;
                        row.col(|ui| text_cell(ui, &s.user));
                        row.col(|ui| text_cell(ui, &s.client_ip));
                        row.col(|ui| text_cell(ui, &s.client_name));
                        row.col(|ui| text_cell(ui, &fmt_time(&s.connect_time)));
                        row.col(|ui| {
                            let (mark, col) = if s.state == crate::wts::ST_ACTIVE {
                                (ui_util::Mark::On, pal.ok)
                            } else if disc {
                                (ui_util::Mark::Off, pal.text_weak)
                            } else {
                                (ui_util::Mark::Half, pal.text)
                            };
                            let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                            ui_util::paint_mark(ui.painter(), r.center(), 4.0, mark, col);
                            text_cell(ui, s.state_text());
                        });
                        row.col(|ui| text_cell(ui, &if disc { fmt_time(&s.disconnect_time) } else { String::new() }));
                        row.col(|ui| text_cell(ui, &s.domain));
                        row.col(|ui| text_cell(ui, &s.idle.map(|v| fmt_duration(v, true)).unwrap_or_default()));
                        row.col(|ui| text_cell(ui, &fmt_time(&s.last_input_time)));
                        row.col(|ui| text_cell(ui, &fmt_time(&s.logon_time)));
                        row.col(|ui| text_cell(ui, &s.id.to_string()));
                        let resp = row.response();
                        if resp.clicked() || resp.secondary_clicked() {
                            clicked_row = Some(s.id);
                        }
                        if resp.secondary_clicked() {
                            menu = Some(s.clone());
                        }
                        resp.context_menu(|ui| {
                            ui.set_min_width(170.0);
                            // Die Sitzung vom Rechtsklick, nicht die Zeile, wie sie jetzt ist
                            let s = menu.as_ref().unwrap_or(s);
                            let has_user = !s.user.is_empty();
                            // Spiegeln und Remoteunterstützung nur bei aktiver Sitzung mit Benutzer
                            let live = has_user && s.state == crate::wts::ST_ACTIVE;
                            if ui_util::tool_button(ui, Glyph::Refresh, t("Aktualisieren", "Refresh"), false).clicked() {
                                act = Some(Act::Refresh);
                                ui.close();
                            }
                            ui.separator();
                            if crate::ui_util::why(ui.add_enabled(has_user, egui::Button::new(t("Abmelden", "Log off"))), (!has_user).then(|| t("In dieser Sitzung ist niemand angemeldet.", "Nobody is signed in to this session."))).clicked() {
                                act = Some(Act::Logoff(s.clone()));
                                ui.close();
                            }
                            if crate::ui_util::why(ui.add_enabled(has_user, egui::Button::new(t("Trennen", "Disconnect"))), (!has_user).then(|| t("In dieser Sitzung ist niemand angemeldet.", "Nobody is signed in to this session."))).clicked() {
                                act = Some(Act::Disconnect(s.clone()));
                                ui.close();
                            }
                            if crate::ui_util::why(ui.add_enabled(has_user, egui::Button::new(t("Nachricht senden", "Send message"))), (!has_user).then(|| t("In dieser Sitzung ist niemand angemeldet.", "Nobody is signed in to this session."))).clicked() {
                                act = Some(Act::Message(s.clone()));
                                ui.close();
                            }
                            ui.separator();
                            for (mode, label) in [
                                (crate::wts::Shadow::View, t("Shadow (nur ansehen)", "Shadow (view only)")),
                                (crate::wts::Shadow::Control, t("Shadow steuern (mit Rückfrage)", "Shadow with control (with consent)")),
                                (crate::wts::Shadow::ControlNoConsent, t("Shadow steuern (ohne Rückfrage)", "Shadow with control (without consent)")),
                            ] {
                                if crate::ui_util::why(ui.add_enabled(live, egui::Button::new(label)), (!live).then(|| t("Geht nur bei einer aktiven Sitzung mit angemeldetem Benutzer.", "Only for an active session with a signed-in user."))).clicked() {
                                    act = Some(Act::Shadow(s.id, mode));
                                    ui.close();
                                }
                            }
                            if crate::ui_util::why(ui.add_enabled(live, egui::Button::new(t("Remoteunterstützung anbieten", "Offer Remote Assistance"))), (!live).then(|| t("Geht nur bei einer aktiven Sitzung mit angemeldetem Benutzer.", "Only for an active session with a signed-in user."))).clicked() {
                                act = Some(Act::OfferRa(s.clone()));
                                ui.close();
                            }
                            ui.separator();
                            if ui.button(t("Alle Prozesse", "All processes")).clicked() {
                                act = Some(Act::AllProcs);
                                ui.close();
                            }
                            if ui.button(t("Benutzer Prozesse", "User processes")).clicked() {
                                act = Some(Act::UserProcs(s.clone()));
                                ui.close();
                            }
                        });
                    });
                });
        });
        self.menu = menu;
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
        let ctx = ui.ctx().clone();
        match act {
            Some(Act::Refresh) => self.refresh(&ctx),
            Some(Act::Logoff(s)) => self.logoff(app, &ctx, s),
            Some(Act::Disconnect(s)) => {
                let what = format!("{} -> {}", t("Getrennt", "Disconnected"), s.user);
                self.spawn(&ctx, move |server| Msg::Done(what, crate::wts::still_same(server, &s).and_then(|_| crate::wts::disconnect(server, s.id)), true));
            }
            Some(Act::Message(s)) => {
                self.msg = Some(MsgWindow { session: s, title: "Remoteject".into(), text: String::new() });
            }
            Some(Act::AllProcs) => {
                self.procs = Some(ProcView { session: None, title: t("Alle Prozesse", "All processes").into(), list: Vec::new(), selected: None, loading: true, error: None });
                self.load_procs(&ctx);
            }
            Some(Act::UserProcs(s)) => {
                let title = tf("Prozesse von {} (Session {})", "Processes of {} (session {})", &[&s.user, &s.id.to_string()]);
                self.procs = Some(ProcView { session: Some(s.id), title, list: Vec::new(), selected: None, loading: true, error: None });
                self.load_procs(&ctx);
            }
            Some(Act::Shadow(id, mode)) => {
                let args = crate::wts::shadow_args(&self.server, id, mode);
                match crate::winutil::shell_execute(&crate::proto_rdp::mstsc_path(), &args, "", false, true) {
                    Ok(_) => app.log("Info", &format!("Shadow -> {} {}", self.server, id), "Remoteject.Sessions.Shadow"),
                    Err(e) => app.error("Shadow", &e),
                }
            }
            Some(Act::OfferRa(s)) => {
                crate::plugins::msra::offer(app, &crate::wts::offer_ra_target(&self.server, &s.domain, &s.user, s.id));
            }
            None => {}
        }
    }

    fn procs_ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        let pal = app.pal;
        let ctx = ui.ctx().clone();
        let Some(p) = self.procs.as_mut() else { return };
        let mut back = false;
        let mut reload = false;
        let mut kill: Option<(u32, String)> = None;
        ui.horizontal(|ui| {
            if ui_util::icon_button(ui, Glyph::ArrowUp, t("Zurück", "Back"), true).clicked() {
                back = true;
            }
            ui.label(egui::RichText::new(p.title.as_str()).color(pal.label_blue).strong());
            if p.loading {
                ui.spinner();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let sel = p.selected.and_then(|pid| p.list.iter().find(|x| x.0 == pid).cloned());
                if ui_util::why(ui_util::icon_button(ui, Glyph::Delete, t("Beenden", "End process"), sel.is_some()), sel.is_none().then(|| t("Erst einen Prozess in der Liste auswählen.", "Select a process in the list first."))).clicked() {
                    if let Some((pid, name, _)) = sel {
                        kill = Some((pid, name));
                    }
                }
                if ui_util::icon_button(ui, Glyph::Refresh, t("Aktualisieren", "Refresh"), !p.loading).clicked() {
                    reload = true;
                }
            });
        });
        if let Some(e) = &p.error {
            ui.colored_label(pal.danger, e);
        }
        let h = ui.available_height() - 26.0;
        let cols = columns(ui.available_width(), &[0.6, 2.0, 0.6]);
        let heads = ["PID", t("Name", "Name"), "Session-ID"];
        let mut clicked: Option<u32> = None;
        egui::Frame::new().fill(pal.grid_bg).stroke(Stroke::new(1.0, pal.grid_line)).show(ui, |ui| {
            table(ui, "wts_procs", cols, h)
                .header(24.0, |mut head| {
                    for name in heads {
                        head.col(|ui| {
                            head_cell(ui, &pal, name, None);
                        });
                    }
                })
                .body(|body| {
                    body.rows(22.0, p.list.len(), |mut row| {
                        let (pid, name, sess) = &p.list[row.index()];
                        row.set_selected(p.selected == Some(*pid));
                        row.col(|ui| text_cell(ui, &pid.to_string()));
                        row.col(|ui| text_cell(ui, name));
                        row.col(|ui| text_cell(ui, &sess.to_string()));
                        if row.response().clicked() {
                            clicked = Some(*pid);
                        }
                    });
                });
        });
        if clicked.is_some() {
            p.selected = clicked;
        }
        if back {
            self.procs = None;
            return;
        }
        if reload {
            self.load_procs(&ctx);
        }
        if let Some((pid, name)) = kill {
            let question = tf("Prozess \"{}\" ({}) auf {} beenden?", "End process \"{}\" ({}) on {}?", &[&name, &pid.to_string(), &self.server]);
            let run = self.job(&ctx, move |server| {
                // Auch Prozessnummern vergibt Windows neu
                let r = crate::wts::processes_checked(server, None).and_then(|l| {
                    if l.iter().any(|p| p.0 == pid && p.1 == name) {
                        crate::wts::kill_process(server, pid)
                    } else {
                        Err(t("Diesen Prozess gibt es nicht mehr.", "This process no longer exists.").into())
                    }
                });
                Msg::Done(format!("{} -> {} ({})", t("Prozess beendet", "Process ended"), name, pid), r, true)
            });
            app.ask(t("Beenden", "End process"), &question, Box::new(move |_app: &mut App| run()));
        }
    }

    fn message_window(&mut self, ctx: &egui::Context, app: &App) {
        let Some(m) = self.msg.as_mut() else { return };
        let mut open = true;
        let mut send = false;
        let mut cancel = false;
        crate::ui_util::titled(ctx, egui::Window::new(t("Nachricht senden", "Send message"))
            .id(egui::Id::unique(("wts_msg", self.server.as_str())))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .min_width(360.0)
            , Glyph::Mail, t("Nachricht senden", "Send message"), Some(&mut open), |ui| {
                ui_util::caption_blue(ui, &app.pal, &tf("An {} (Session {})", "To {} (session {})", &[&m.session.user, &m.session.id.to_string()]));
                ui_util::caption(ui, t("Titel", "Title"));
                ui_util::text_full(ui, &mut m.title, true);
                ui_util::caption(ui, t("Nachricht", "Message"));
                ui.add(egui::TextEdit::multiline(&mut m.text).desired_width(f32::INFINITY).desired_rows(5));
                ui.add_space(6.0);
                ui_util::footer_right(ui, |ui| {
                    if ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), true).clicked() {
                        cancel = true;
                    }
                    if ui_util::why(ui_util::icon_button(ui, Glyph::Mail, t("Senden", "Send"), !m.text.trim().is_empty()), ui_util::missing(&[(m.text.trim().is_empty(), t("Nachricht", "Message"))]).as_deref()).clicked() {
                        send = true;
                    }
                });
            });
        if send {
            let (s, title, text) = (m.session.clone(), m.title.clone(), m.text.clone());
            let what = format!("{} -> {}", t("Nachricht gesendet", "Message sent"), s.user);
            self.spawn(ctx, move |server| Msg::Done(what, crate::wts::still_same(server, &s).and_then(|_| crate::wts::send_message(server, s.id, &title, &text)), false));
        }
        if send || cancel || !open {
            self.msg = None;
        }
    }
}

impl TabView for WtsTab {
    fn title(&self) -> String {
        format!("{} [{}]", t("Sitzungen", "Sessions"), self.server)
    }
    fn glyph(&self) -> Glyph {
        Glyph::Users
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        let ctx = ui.ctx().clone();
        if !self.started {
            self.started = true;
            self.cred = self.find_cred(app);
            self.refresh(&ctx);
        }
        self.poll(app, &ctx);
        let pal = app.pal;
        ui.horizontal(|ui| {
            ui.label("Server");
            let r = ui.add(egui::TextEdit::singleline(&mut self.input).desired_width(220.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui_util::icon_button_w(ui, Glyph::Refresh, t("Aktualisieren", "Refresh"), !self.loading && !self.input.trim().is_empty(), 100.0).clicked() || enter {
                let s = crate::target::host_of(&self.input);
                if !s.is_empty() {
                    if !s.eq_ignore_ascii_case(&self.server) {
                        self.set_server(app, s);
                    }
                    self.refresh(&ctx);
                }
            }
            if self.loading {
                ui.spinner();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(egui::RichText::new(tf("{} Sitzungen", "{} sessions", &[&self.sessions.len().to_string()])).color(pal.text_weak));
            });
        });
        if let Some(e) = &self.error {
            ui.colored_label(pal.danger, format!("{}: {e}", t("Fehler beim Abrufen der Sitzungen", "Error reading the sessions")));
        }
        ui.add_space(2.0);
        if self.procs.is_some() {
            self.procs_ui(ui, app);
        } else {
            self.sessions_ui(ui, app);
        }
        self.message_window(&ctx, app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Connection, Credential, ROOT_FOLDER};

    fn session(id: u32, user: &str) -> WtsSession {
        WtsSession { id, user: user.into(), ..Default::default() }
    }

    fn reply(tab: &WtsTab, stand: u64, server: &str, msg: Msg) {
        tab.tx.send(Reply { stand, server: server.into(), msg }).unwrap();
    }

    /// Nach einem Wechsel des Servers ist die Liste leer, und was der alte noch schickt, füllt sie
    /// nicht: sonst träfe "Abmelden" dieselbe Nummer auf dem neuen.
    #[test]
    fn stale_results_of_old_server_are_dropped() {
        let (_g, mut app) = crate::testutil::demo_app("wts-stand", None);
        let ctx = egui::Context::default();
        let mut tab = WtsTab::new("srv-a.invalid:3390");
        assert_eq!(tab.server, "srv-a.invalid");
        reply(&tab, 0, "srv-a.invalid", Msg::Sessions(Ok(vec![session(1, "anna"), session(2, "bernd")])));
        tab.poll(&mut app, &ctx);
        assert_eq!((tab.sessions.len(), tab.view.len()), (2, 2));
        tab.selected = Some(2);
        tab.msg = Some(MsgWindow { session: session(2, "bernd"), title: String::new(), text: String::new() });

        tab.set_server(&app, "srv-b.invalid".into());
        assert!(tab.sessions.is_empty() && tab.view.is_empty() && tab.selected.is_none() && tab.msg.is_none());
        tab.loading = true;
        reply(&tab, 0, "srv-a.invalid", Msg::Sessions(Ok(vec![session(2, "bernd")])));
        reply(&tab, 0, "srv-a.invalid", Msg::Done("Abgemeldet -> bernd".into(), Ok(()), true));
        tab.poll(&mut app, &ctx);
        assert!(tab.sessions.is_empty() && tab.loading, "der neue Server lädt noch");
        reply(&tab, 1, "srv-b.invalid", Msg::Sessions(Ok(vec![session(2, "carla")])));
        tab.poll(&mut app, &ctx);
        assert_eq!(tab.sessions[0].user, "carla");
    }

    /// Prozesse der vorher geöffneten Sitzung landen nicht in der Ansicht der nächsten.
    #[test]
    fn processes_belong_to_open_view() {
        let (_g, mut app) = crate::testutil::demo_app("wts-prozesse", None);
        let mut tab = WtsTab::new("srv-a.invalid");
        tab.procs = Some(ProcView { session: Some(2), title: String::new(), list: Vec::new(), selected: None, loading: true, error: None });
        reply(&tab, 0, "srv-a.invalid", Msg::Procs(Some(1), Ok(vec![(100, "a.exe".into(), 1)])));
        tab.poll(&mut app, &egui::Context::default());
        assert!(tab.procs.as_ref().is_some_and(|p| p.list.is_empty() && p.loading));
        reply(&tab, 0, "srv-a.invalid", Msg::Procs(Some(2), Ok(vec![(200, "b.exe".into(), 2)])));
        tab.poll(&mut app, &egui::Context::default());
        assert_eq!(tab.procs.unwrap().list.len(), 1);
    }

    /// Eine Rückfrage behält Server und Sitzung, auch wenn der Tab inzwischen woanders steht.
    #[test]
    fn job_keeps_server_of_question() {
        let (_g, app) = crate::testutil::demo_app("wts-rueckfrage", None);
        let mut tab = WtsTab::new("srv-a.invalid");
        let run = tab.job(&egui::Context::default(), |s| Msg::Done(s.to_string(), Ok(()), true));
        tab.set_server(&app, "srv-b.invalid".into());
        run();
        let r = tab.rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!((r.stand, r.server.as_str()), (0, "srv-a.invalid"));
        assert!(matches!(r.msg, Msg::Done(s, _, _) if s == "srv-a.invalid"));
    }

    /// Anmeldedaten finden: mit Port, IPv6 in Klammern, RDP vor SSH, nie die einer Webseite.
    #[test]
    fn find_cred_compares_hosts() {
        let (_g, mut app) = crate::testutil::demo_app("wts-cred", None);
        let mut add = |protocol: Protocol, target: &str, user: &str| {
            let mut cr = Credential::new(protocol, false);
            cr.username = user.into();
            cr.password = "x".into();
            cr.scope = ROOT_FOLDER.into();
            let mut c = Connection::new(ROOT_FOLDER, protocol);
            (c.name, c.target, c.credential) = (user.into(), target.into(), Some(cr.id.clone()));
            assert!(app.save_cred(cr) && app.save_conn(c));
        };
        add(Protocol::Web, "https://srv-x.invalid/login", "web");
        add(Protocol::Putty, "srv-x.invalid", "ssh");
        add(Protocol::Rdp, "SRV-X.invalid:3390", "rdp");
        add(Protocol::Rdp, "[2001:db8::7]:3390", "v6");
        add(Protocol::Web, "https://nur-web.invalid", "web2");
        let user = |s: &str| WtsTab::new(s).find_cred(&app).map(|c| c.user);
        assert_eq!(user("srv-x.invalid").as_deref(), Some("rdp"));
        assert_eq!(user("2001:db8::7").as_deref(), Some("v6"));
        assert_eq!(user("nur-web.invalid"), None);
        assert_eq!(user("fremd.invalid"), None);
    }
}
