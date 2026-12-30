//! Rückfragen des eingebauten Terminals (`crate::term::tab`): "Anmelden als", wenn die Anmeldedaten
//! keinen Benutzer haben, und die Fragen von ssh (`SshDlg` aus `dialogs::vnc`). Eine Sitzung mit
//! offener Frage wartet; `ask_pending` stellt sie je Bild höchstens einmal.

use super::vnc::{close_session_tab, SshDlg};
use crate::app::{App, DialogView};
use crate::i18n::t;
use crate::icons::Glyph;
use crate::term::tab::{TermQuestion, TermTab};
use crate::ui_util::{self, caption};
use egui::{vec2, RichText};

/// Einmal je Bild nach `Sessions::tick`. Gesperrt bleibt alles stehen; Sperren schließt offene
/// Dialoge, danach wird neu gefragt (`TermTab::asked`).
pub fn ask_pending(app: &mut App) {
    if app.locked {
        return;
    }
    let stand = app.dialog_stand();
    let ids: Vec<u64> = app.sessions.list.iter().filter(|s| s.term.as_ref().is_some_and(|t| t.question().is_some() && t.asked != Some(stand))).map(|s| s.id).collect();
    for id in ids {
        let Some(s) = app.sessions.get_mut(id) else { continue };
        let name = s.spec.name.clone();
        let Some(tt) = s.term.as_mut() else { continue };
        let Some(q) = tt.question().cloned() else { continue };
        tt.asked = Some(stand);
        let (session, host) = (Some((id, tt.serial)), tt.host().to_string());
        match q {
            TermQuestion::User => app.open_dialog(Box::new(UserDlg { session, name, host, user: String::new(), focus: true })),
            TermQuestion::Ssh(ask) => app.open_dialog(Box::new(SshDlg { session, name, host, ask, input: Default::default(), focus: true, terminal: true })),
        }
    }
}

/// Die Sitzung, solange sie noch auf den Benutzernamen wartet
fn waiting(app: &mut App, (id, serial): (u64, u64)) -> Option<&mut TermTab> {
    app.sessions.get_mut(id)?.term.as_mut().filter(|t| t.serial == serial && t.question() == Some(&TermQuestion::User))
}

/// "Anmelden als": Benutzername für diese Sitzung, wie PuTTY mit "login as:". Gespeichert wird nichts.
pub(crate) struct UserDlg {
    /// `None` bei Fotos
    pub session: Option<(u64, u64)>,
    pub name: String,
    pub host: String,
    pub user: String,
    pub focus: bool,
}

impl UserDlg {
    fn answer(&self, app: &mut App) {
        let Some(s) = self.session else { return };
        if let Some(tt) = waiting(app, s) {
            tt.set_user(&self.user);
        }
        app.sessions.request_focus(s.0);
    }

    /// Abgebrochen: die Sitzung endet wie mit "Schließen" am Tab
    fn give_up(&self, app: &mut App) {
        if let Some(s) = self.session.filter(|s| waiting(app, *s).is_some()) {
            close_session_tab(app, s.0);
        }
    }
}

impl DialogView for UserDlg {
    fn modal(&self) -> bool {
        false
    }

    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.session.is_some_and(|s| waiting(app, s).is_none()) {
            return false;
        }
        let title = t("Anmelden als", "Log in as");
        let pal = app.pal;
        let (mut open, mut ok, mut cancel) = (true, false, false);
        let id = egui::Id::unique(("term_user_dlg", self.session));
        ui_util::titled(ctx, egui::Window::new(title).id(id).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(340.0).max_width(420.0), Glyph::User, title, Some(&mut open), |ui| {
            ui.label(RichText::new(format!("{} ({})", self.name, self.host)).color(pal.label_blue).size(14.0));
            ui.add_space(4.0);
            ui.label(t("In den Anmeldedaten steht kein Benutzername.", "The credentials hold no user name."));
            caption(ui, t("Benutzername", "User name"));
            let r = ui_util::text_full(ui, &mut self.user, true);
            if std::mem::take(&mut self.focus) {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.label(RichText::new(t("Gilt nur für diese Verbindung und wird nicht gespeichert.", "Only used for this connection, not saved.")).color(pal.text_weak));
            ui.add_space(8.0);
            let ready = !self.user.trim().is_empty();
            ui_util::footer_row(ui, |ui| {
                let r = ui_util::button_group(ui, &[(&Glyph::Connect, t("Anmelden", "Sign in"), ready), (&Glyph::Cancel, t("Abbrechen", "Cancel"), true)]);
                let main = ui_util::why(r[0].clone(), ui_util::missing(&[(self.user.trim().is_empty(), t("Benutzername", "User name"))]).as_deref());
                ok = ready && (main.clicked() || enter);
                cancel = r[1].clicked();
            });
        });
        if ok {
            self.answer(app);
        } else if cancel || !open {
            self.give_up(app);
        }
        open && !ok && !cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Tab;
    use crate::model::*;
    use crate::vnc::ssh::{Ask, AskKind};
    use std::time::{Duration, Instant};

    /// Programm mit einer Verbindung im eingebauten Terminal, Benutzer `user` (leer: keiner), als
    /// aktiver Tab. Statt ssh läuft `cmd.exe` mit `args`.
    pub fn app_with_terminal(tag: &str, user: &str, extra: CredentialExtra, args: &[&str]) -> (std::sync::MutexGuard<'static, ()>, App, u64) {
        let (g, mut app) = crate::testutil::demo_app(tag, None);
        crate::session::test_hook::SSH_READY.with(|h| *h.borrow_mut() = Some(Ok(crate::term::tab::tests::system("cmd.exe"))));
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Putty);
        c.name = "linux".into();
        c.target = "srv1".into();
        app.save_conn(c.clone());
        let mut cr = Credential::new(Protocol::Putty, false);
        cr.username = user.into();
        cr.password = "geheim".into();
        cr.extra = extra;
        app.connect(&c.id, Some(cr));
        let Some(Tab::Session { id }) = app.tabs.last() else { panic!("Tab erwartet") };
        let id = *id;
        let tt = app.sessions.get_mut(id).and_then(|s| s.term.as_mut()).expect("eingebautes Terminal");
        crate::term::tab::tests::cmd(tt, args);
        (g, app, id)
    }

    /// Einige Bilder der Dialoge; gibt die Beschriftungen zurück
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

    fn tick_until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
        let until = Instant::now() + Duration::from_secs(30);
        while !done(app) {
            assert!(Instant::now() < until, "{what}");
            app.tick_sessions();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn term(app: &mut App, id: u64) -> &mut TermTab {
        app.sessions.get_mut(id).and_then(|s| s.term.as_mut()).expect("Terminal")
    }

    /// Ohne Benutzer: Dialog "Anmelden als", erst danach startet die Sitzung mit diesem Benutzer.
    /// Abbrechen schließt den Tab.
    #[test]
    fn user_dialog_before_start() {
        let (_g, mut app, id) = app_with_terminal("term-user", "", CredentialExtra::default(), &["/c", "exit", "0"]);
        app.tick_sessions();
        app.tick_sessions();
        assert_eq!(app.new_dialogs.len(), 1, "genau ein Dialog");
        let seen = dialogs(&mut app);
        assert!(seen.iter().any(|l| l == "Anmelden als") && seen.iter().any(|l| l.contains("linux (srv1)")), "{seen:?}");
        assert!(term(&mut app, id).launched.lock().unwrap().is_none());
        let serial = term(&mut app, id).serial;
        UserDlg { session: Some((id, serial)), name: String::new(), host: String::new(), user: "admin ".into(), focus: false }.answer(&mut app);
        dialogs(&mut app);
        assert!(app.dialogs.is_empty(), "Dialog schließt sich mit der Frage");
        tick_until(&mut app, "gestartet", |app| app.sessions.get(id).is_some_and(|s| s.connected_at.is_some()));
        let args = term(&mut app, id).launched.lock().unwrap().clone().unwrap();
        assert!(args.windows(2).any(|w| w == ["-l", "admin"]), "{args:?}");

        // Abbrechen schließt den Tab
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Putty);
        c.target = "srv2".into();
        app.save_conn(c.clone());
        app.connect(&c.id, Some(Credential::new(Protocol::Putty, false)));
        let id = app.active_session().expect("Tab");
        app.tick_sessions();
        assert_eq!(term(&mut app, id).question(), Some(&TermQuestion::User));
        let serial = term(&mut app, id).serial;
        UserDlg { session: Some((id, serial)), name: String::new(), host: String::new(), user: String::new(), focus: false }.give_up(&mut app);
        tick_until(&mut app, "Tab zu", |app| app.sessions.get(id).is_none());
        assert!(!app.tabs.iter().any(|t| matches!(t, Tab::Session { id: x } if *x == id)));
    }

    /// Review Focus 5: Tab schließen, während ssh fragt: Programm beendet, Temp-Datei des Schlüssels
    /// weg, kein Dialog mehr offen, die Frage abgelehnt.
    #[test]
    fn closing_tab_cleans_up() {
        let key = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/term/testkeys/ed25519.openssh")).unwrap();
        let extra = CredentialExtra { ssh_key_embedded: true, ssh_key_data: crate::app::base64_encode(&key), ssh_key: "id_ed25519".into(), ..Default::default() };
        // cmd ohne Befehl wartet auf Eingabe
        let (_g, mut app, id) = app_with_terminal("term-close", "root", extra, &[]);
        tick_until(&mut app, "gestartet", |app| app.sessions.get(id).is_some_and(|s| s.connected_at.is_some()));
        let (pid, file) = (term(&mut app, id).shell().unwrap().pid(), term(&mut app, id).key_path().expect("Temp-Datei"));
        assert!(pid != 0 && crate::winutil::process_alive(pid) && file.is_file());
        assert!(file.file_name().unwrap().to_string_lossy().starts_with("rdpm-key-"));
        let rx = term(&mut app, id).ssh_asks(Ask { kind: AskKind::Secret, text: "root@srv1's password:".into(), again: false });
        app.tick_sessions();
        let seen = dialogs(&mut app);
        assert!(seen.iter().any(|l| l.contains("Der SSH-Server fragt nach")), "{seen:?}");
        assert_eq!(app.dialogs.len(), 1);

        let i = app.tabs.iter().position(|t| matches!(t, Tab::Session { id: x } if *x == id)).unwrap();
        app.close_tab(i);
        assert!(!file.exists(), "Temp-Datei des Schlüssels sofort weg");
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_err(), "Frage abgelehnt");
        tick_until(&mut app, "Sitzung weg", |app| app.sessions.get(id).is_none());
        assert!(!app.tabs.iter().any(|t| matches!(t, Tab::Session { id: x } if *x == id)), "Tab zu");
        dialogs(&mut app);
        assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty(), "kein Dialog mehr");
        let until = Instant::now() + Duration::from_secs(10);
        while crate::winutil::process_alive(pid) {
            assert!(Instant::now() < until, "Programm läuft noch");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `exit` (Code 0) schließt den Tab
    #[test]
    fn clean_exit_closes_tab() {
        let (_g, mut app, id) = app_with_terminal("term-clean", "root", CredentialExtra::default(), &["/c", "exit", "0"]);
        tick_until(&mut app, "Tab zu", |app| app.sessions.get(id).is_none());
        assert!(app.tabs.iter().all(|t| !matches!(t, Tab::Session { .. })));
        let log = app.db.load_log("2000-01-01", "2100-01-01");
        assert!(log.iter().any(|e| e.message.contains("linux") && e.message.contains("root@srv1")), "Logbuch mit Benutzer und Server");
        assert!(!log.iter().any(|e| e.message.contains("geheim")), "kein Kennwort im Logbuch");
    }

    /// `exit` nach einem gescheiterten Befehl gibt dessen Code weiter (bash: 127 bei "command not
    /// found"): das Ende kommt trotzdem von der Shell, der Tab schließt wie bei PuTTY
    #[test]
    fn exit_with_shell_code_closes_tab() {
        let (_g, mut app, id) = app_with_terminal("term-code127", "root", CredentialExtra::default(), &["/c", "exit", "127"]);
        tick_until(&mut app, "Tab zu", |app| app.sessions.get(id).is_none());
        assert!(app.tabs.iter().all(|t| !matches!(t, Tab::Session { .. })));
    }

    /// Ende mit Fehler: Tab bleibt mit Meldung, "Neu verbinden" startet im selben Tab neu
    #[test]
    fn failed_exit_keeps_tab_with_reconnect() {
        let (_g, mut app, id) = app_with_terminal("term-failed", "root", CredentialExtra::default(), &["/c", "exit", "255"]);
        tick_until(&mut app, "beendet", |app| app.sessions.get(id).is_some_and(|s| s.state == crate::session::SessState::Closed));
        app.tick_sessions();
        assert!(app.tabs.iter().any(|t| matches!(t, Tab::Session { id: x } if *x == id)), "Tab bleibt");
        let text = term(&mut app, id).failure_text().map(str::to_string).expect("Meldung");
        assert!(text.contains("ssh"), "{text}");
        assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty(), "Meldung steht im Tab, nicht im Dialog");
        crate::term::tab::tests::cmd(term(&mut app, id), &[]);
        app.sessions.term_reconnect(id);
        assert!(term(&mut app, id).failure_text().is_none());
        tick_until(&mut app, "wieder verbunden", |app| app.sessions.get(id).is_some_and(|s| s.state == crate::session::SessState::Connected));
        // Schließen des Tabs nach "Neu verbinden"
        let i = app.tabs.iter().position(|t| matches!(t, Tab::Session { id: x } if *x == id)).unwrap();
        app.close_tab(i);
        tick_until(&mut app, "Sitzung weg", |app| app.sessions.get(id).is_none());
    }

    /// Geht das eingebaute Terminal nicht, steht der Grund im Logbuch (Klasse Warning)
    #[test]
    fn fallback_is_logged() {
        let (_g, mut app) = crate::testutil::demo_app("term-fallback", None);
        crate::session::test_hook::SSH_READY.with(|h| *h.borrow_mut() = Some(Err("ssh.exe fehlt im Test".into())));
        let exe = std::env::temp_dir().join(format!("rdpm-term-fallback-{}-putty.exe", std::process::id()));
        std::fs::write(&exe, b"MZ").unwrap();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Putty);
        c.name = "altes-ssh".into();
        c.target = "srv1".into();
        let mut spec = app.build_spec(&c, None);
        spec.settings = ProtoSettings::Putty(PuttySettings { builtin: Some(true), profile: "rdpm-test".into(), ..Default::default() });
        spec.putty_cfg.putty_path = exe.display().to_string();
        let id = app.sessions.start(spec, false).expect("PuTTY statt Terminal");
        app.tick_sessions();
        let log = app.db.load_log("2000-01-01", "2100-01-01");
        let e = log.iter().find(|e| e.message.contains("ssh.exe fehlt im Test")).expect("im Logbuch");
        assert_eq!((e.class.as_str(), e.target.as_str()), ("Warning", "Remoteject.Session.Terminal"));
        assert!(e.message.starts_with("altes-ssh: "), "{}", e.message);
        app.sessions.remove(id);
        let _ = std::fs::remove_file(&exe);
    }

    /// Reconnect markiert: bricht eine Sitzung nach dem Verbinden mit Fehler ab, bleibt der Tab mit
    /// Meldung (die Liste `reconnect_ids` ist seit dem Verbinden leer, nichts öffnet einen neuen).
    /// Kam sie nie zustande, geht der Tab, das automatische Neuverbinden übernimmt.
    #[test]
    fn reconnect_marked_failure_keeps_tab_after_connect() {
        let (_g, mut app, id) = app_with_terminal("term-reconnect", "root", CredentialExtra::default(), &["/c", "exit", "255"]);
        let conn = app.sessions.get(id).unwrap().spec.conn_id.clone();
        app.toggle_reconnect(&conn, true);
        assert!(app.sessions.get(id).unwrap().reconnect);
        tick_until(&mut app, "beendet", |app| app.sessions.get(id).is_some_and(|s| s.state == crate::session::SessState::Closed));
        app.tick_sessions();
        assert!(app.reconnect_ids.is_empty(), "beim Verbinden geleert");
        assert!(app.tabs.iter().any(|t| matches!(t, Tab::Session { id: x } if *x == id)), "Tab bleibt");
        assert!(term(&mut app, id).failure_text().is_some_and(|t| t.contains("ssh")));

        // Nie verbunden: Tab geht, die Verbindung bleibt zum Neuverbinden vorgemerkt
        app.connect(&conn, None);
        let id2 = app.active_session().expect("zweiter Tab");
        assert_ne!(id2, id);
        app.toggle_reconnect(&conn, true);
        term(&mut app, id2).fail("ssh.exe fehlt".into());
        app.tick_sessions();
        assert!(app.sessions.get(id2).is_none() && !app.tabs.iter().any(|t| matches!(t, Tab::Session { id: x } if *x == id2)));
        assert!(app.reconnect_ids.iter().any(|r| same_id(r, &conn)), "vorgemerkt");
    }
}
