//! Eine Sitzung des eingebauten Terminals im Tab (`session.rs` hält sie in `Session::term`): Ablauf
//! vom fehlenden Benutzernamen über den Start von ssh bis zum Ende, die Fragen von ssh und was das
//! Kontextmenü des Tabs braucht. Was den Benutzer braucht, steht als [`TermQuestion`] an und wird
//! von `dialogs::term` beantwortet; bis dahin geht es nicht weiter.
//!
//! Gestartet wird in einem eigenen Thread: Schlüssel umwandeln, Mitschrift anlegen (der Datenordner
//! kann auf einem Netzlaufwerk liegen) und ssh starten halten die Oberfläche nicht auf.

use super::key::{key_for_ssh, KeyFile};
use super::login::{ssh_ready, ShellLogin};
use super::session::{Askpass, Shell, ShellState};
use super::transcript::{Failure, Transcript};
use super::view::{Look, ViewState};
use crate::i18n::{t, tf};
use crate::model::{CredentialExtra, ProtoSettings, PuttySettings};
use crate::session::LaunchSpec;
use crate::vnc::ssh::{Ask, Desk, Reply};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use zeroize::Zeroizing;

/// Größe bis zum ersten Bild, danach gibt die Ansicht die des Tabs weiter
const START_SIZE: (u16, u16) = (80, 24);

/// Worauf die Sitzung wartet
#[derive(Clone, Debug, PartialEq)]
pub enum TermQuestion {
    /// In den Anmeldedaten steht kein Benutzername: "Anmelden als"
    User,
    /// ssh fragt (Schlüssel eines neuen Servers, Kennwort, Passphrase, Einmalcode)
    Ssh(Ask),
}

#[derive(Debug, PartialEq)]
pub enum TermStep {
    /// ssh läuft
    Connected,
    /// Zu Ende. `clean`: die Shell auf dem Server hat beendet (`exit`, jeder Code unter 255, wie
    /// PuTTY) oder der Benutzer hat geschlossen, sonst steht in `text`, was schiefging
    Ended { clean: bool, text: Option<String> },
}

/// Was eine laufende Sitzung hält
struct Started {
    shell: Shell,
    /// Temp-Datei des Schlüssels, verschwindet mit dem Wert
    key: Option<KeyFile>,
    /// Schreibfehler der Mitschrift, geht beim Übergang nach `Running` an den `TermTab`
    failure: Option<Failure>,
    /// Die Mitschrift ließ sich nicht anlegen (Grund ohne Inhalt), ebenso
    transcript_error: Option<String>,
}

enum Phase {
    /// Noch nicht gestartet: wartet auf den Benutzernamen oder den nächsten `poll`
    Idle,
    Starting(mpsc::Receiver<Result<Started, String>>),
    Running(Started),
    /// Zu Ende. Die Shell bleibt, damit ihr letztes Bild (mit der Meldung von ssh) zu sehen ist
    Ended { shell: Option<Shell>, clean: bool, text: Option<String> },
}

/// Auftrag an den Start-Thread
struct Order {
    login: ShellLogin,
    extra: CredentialExtra,
    /// Hinterlegtes Kennwort ohne OTP-Code: Passphrase einer Schlüsseldatei (verschlüsselte `.ppk`
    /// oder OpenSSH-Schlüssel)
    passphrase: Zeroizing<String>,
    /// Antwort auf die Kennwortfrage von ssh ohne Schlüsseldatei (mit OTP-Code, wenn die
    /// Anmeldedaten ihn anhängen)
    password: Zeroizing<String>,
    desk: Desk,
    /// Mitschrift: Datenordner und Verbindungsname
    transcript: Option<(PathBuf, String)>,
    #[cfg(test)]
    program: Option<(PathBuf, Vec<String>)>,
    #[cfg(test)]
    first: Vec<String>,
    #[cfg(test)]
    launched: std::sync::Arc<std::sync::Mutex<Option<Vec<String>>>>,
}

pub struct TermTab {
    /// Unterscheidet die Verbindungen einer Sitzung ("Neu verbinden"), für offene Dialoge
    pub serial: u64,
    spec: LaunchSpec,
    settings: PuttySettings,
    data_dir: PathBuf,
    /// Benutzer für ssh: aus den Anmeldedaten oder "Anmelden als"
    user: String,
    question: Option<TermQuestion>,
    desk: Desk,
    reply: Option<Reply>,
    /// Stand von `App::dialog_stand`, zu dem die Frage zuletzt gestellt wurde: Sperren schließt
    /// Dialoge, danach wird neu gefragt
    pub asked: Option<(u64, u64)>,
    phase: Phase,
    /// Vom Benutzer geschlossen; `Some(false)`: das Ende ist noch nicht gemeldet
    closed: Option<bool>,
    /// Ein Fehler der Mitschrift wurde gemeldet
    transcript_told: bool,
    /// Schreibfehler der Mitschrift dieser Verbindung. Bleibt über das Ende hinaus: ein Fehler beim
    /// letzten Schreiben steht erst fest, wenn die Shell schon zu Ende ist
    failure: Option<Failure>,
    /// Die Mitschrift ließ sich nicht anlegen (Grund ohne Inhalt)
    transcript_error: Option<String>,
    /// `fail`: der nächste `poll` meldet das Ende mit dieser Meldung
    doomed: Option<String>,
    pub view: ViewState,
    pub look: Look,
    /// Foto: die Markierung kommt nach dem ersten Bild, denn die Größenanpassung hebt sie auf
    demo_select: bool,
    /// Tests: dieses Programm statt ssh
    #[cfg(test)]
    pub program: Option<(PathBuf, Vec<String>)>,
    /// Tests: Argumente vor denen für ssh (Praxistest: eigene known_hosts, keine Konfiguration)
    #[cfg(test)]
    pub first: Vec<String>,
    /// Tests: die Befehlszeile für ssh, wie sie gebaut wurde
    #[cfg(test)]
    pub launched: std::sync::Arc<std::sync::Mutex<Option<Vec<String>>>>,
}

/// Ansicht, die im nächsten Bild den Tastaturfokus holt
fn focused_view() -> ViewState {
    let mut v = ViewState::default();
    v.request_focus = true;
    v
}

fn next_serial() -> u64 {
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl TermTab {
    /// Sitzung, die noch nicht läuft; `None`, wenn die Verbindung nicht im eingebauten Terminal
    /// läuft. `data_dir`: Datenordner für die Mitschrift.
    pub fn pending(spec: &LaunchSpec, data_dir: &Path) -> Option<TermTab> {
        let ProtoSettings::Putty(p) = &spec.settings else { return None };
        if !p.uses_builtin() {
            return None;
        }
        let user = spec.login().0.trim().to_string();
        let question = user.is_empty().then_some(TermQuestion::User);
        Some(TermTab {
            serial: next_serial(),
            spec: spec.clone(),
            settings: p.clone(),
            data_dir: data_dir.to_path_buf(),
            user,
            question,
            desk: Desk::default(),
            reply: None,
            asked: None,
            phase: Phase::Idle,
            closed: None,
            transcript_told: false,
            failure: None,
            transcript_error: None,
            doomed: None,
            view: focused_view(),
            look: Look::from_settings(p),
            demo_select: false,
            #[cfg(test)]
            program: None,
            #[cfg(test)]
            first: Vec::new(),
            #[cfg(test)]
            launched: Default::default(),
        })
    }

    pub fn question(&self) -> Option<&TermQuestion> {
        self.question.as_ref()
    }

    fn ask(&mut self, q: TermQuestion) {
        self.question = Some(q);
        self.asked = None;
    }

    /// Antwort auf "Anmelden als". Gilt nur für diese Sitzung (auch für "Neu verbinden").
    pub fn set_user(&mut self, user: &str) {
        self.user = user.trim().to_string();
        if self.question == Some(TermQuestion::User) {
            self.question = None;
            self.asked = None;
        }
    }

    /// Benutzer für ssh, Server und Verbindungsname (Logbuch, Dialoge)
    pub fn user(&self) -> &str {
        &self.user
    }

    pub fn host(&self) -> &str {
        self.spec.host.trim()
    }

    /// Antwort auf die Frage von ssh. Abgelehnt wird mit dem Ende der Sitzung.
    pub fn answer_ssh(&mut self, text: &str) {
        if !matches!(self.question, Some(TermQuestion::Ssh(_))) {
            return;
        }
        self.question = None;
        if let Some(r) = self.reply.take() {
            let _ = r.send(Zeroizing::new(text.to_string()));
        }
    }

    /// Startet ssh im Hintergrund; ob es klappt, meldet `poll`. `Err` nur, wenn es so nicht geht
    /// (Benutzername fehlt noch, läuft schon).
    pub fn start(&mut self) -> Result<(), String> {
        if !matches!(self.phase, Phase::Idle) || self.closed.is_some() {
            return Err(t("Die Sitzung läuft schon.", "The session is already running.").into());
        }
        if self.user.is_empty() {
            self.ask(TermQuestion::User);
            return Err(t("Der Benutzername fehlt noch.", "The user name is still missing.").into());
        }
        let p = &self.settings;
        let order = Order {
            login: ShellLogin {
                host: self.spec.host.trim().to_string(),
                port: if p.port == 0 { 22 } else { p.port },
                user: self.user.clone(),
                key_file: String::new(),
                compression: p.compression,
                keepalive: p.keepalive,
                dir: self.spec.start_dir.clone(),
            },
            extra: self.spec.cred_extra.clone(),
            passphrase: Zeroizing::new(self.spec.password.clone()),
            password: Zeroizing::new(self.spec.login().1),
            desk: self.desk.clone(),
            transcript: p.transcript.then(|| (self.data_dir.clone(), self.spec.name.clone())),
            #[cfg(test)]
            program: self.program.clone(),
            #[cfg(test)]
            first: self.first.clone(),
            #[cfg(test)]
            launched: self.launched.clone(),
        };
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("term-start".into()).spawn(move || {
            // Ist niemand mehr da (Tab geschlossen), fällt das Ergebnis hier weg: ssh endet, die
            // Temp-Datei des Schlüssels verschwindet
            let _ = tx.send(launch(order));
            crate::web::wake();
        });
        match spawned {
            Ok(_) => {
                self.phase = Phase::Starting(rx);
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Einmal je Bild: Fragen von ssh abholen, den Start anstoßen und das Ende erkennen.
    pub fn poll(&mut self) -> Vec<TermStep> {
        if let Some(told) = &mut self.closed {
            if std::mem::replace(told, true) {
                return Vec::new();
            }
            return vec![TermStep::Ended { clean: true, text: None }];
        }
        if let Some((ask, reply)) = self.desk.take() {
            self.reply = Some(reply);
            self.ask(TermQuestion::Ssh(ask));
        }
        let mut steps = Vec::new();
        if let Some(text) = self.doomed.take() {
            steps.push(self.end(None, false, Some(text)));
            return steps;
        }
        match &mut self.phase {
            Phase::Idle if self.question.is_none() => {
                if let Err(e) = self.start() {
                    if self.question.is_none() {
                        steps.push(self.end(None, false, Some(e)));
                    }
                }
            }
            Phase::Idle | Phase::Ended { .. } => {}
            Phase::Starting(rx) => match rx.try_recv() {
                Ok(Ok(mut started)) => {
                    self.failure = started.failure.take();
                    self.transcript_error = started.transcript_error.take();
                    self.phase = Phase::Running(started);
                    steps.push(TermStep::Connected);
                }
                Ok(Err(e)) => steps.push(self.end(None, false, Some(e))),
                Err(mpsc::TryRecvError::Disconnected) => {
                    steps.push(self.end(None, false, Some(t("Das Terminal ließ sich nicht starten.", "The terminal could not be started.").into())))
                }
                Err(mpsc::TryRecvError::Empty) => {}
            },
            Phase::Running(r) => match r.shell.state() {
                ShellState::Running => {}
                // Unter 255 gibt ssh den Code der Shell weiter: `exit` nach einem gescheiterten
                // Befehl ist trotzdem ein normales Ende. 255 meldet ssh selbst (Verbindung,
                // Anmeldung), größere Werte gibt es nur bei einem Absturz von ssh.exe.
                ShellState::Ended { code: ..=254 } => {
                    let shell = self.take_shell();
                    steps.push(self.end(shell, true, None));
                }
                ShellState::Ended { code } => {
                    let shell = self.take_shell();
                    let key = self.settings_key_name();
                    let text = shell.as_ref().map(screen_text).and_then(|s| explain(&last_words(&s)?, &key)).unwrap_or_else(|| ended_with(code));
                    steps.push(self.end(shell, false, Some(text)));
                }
                ShellState::Failed(e) => {
                    let shell = self.take_shell();
                    steps.push(self.end(shell, false, Some(e)));
                }
            },
        }
        steps
    }

    fn take_shell(&mut self) -> Option<Shell> {
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Running(r) => Some(r.shell),
            Phase::Ended { shell, .. } => shell,
            _ => None,
        }
    }

    /// Name des Schlüssels für Meldungen
    fn settings_key_name(&self) -> String {
        let e = &self.spec.cred_extra;
        if e.ssh_key.is_empty() { e.ssh_key_ext.clone() } else { e.ssh_key.clone() }
    }

    fn end(&mut self, shell: Option<Shell>, clean: bool, text: Option<String>) -> TermStep {
        // Offene Frage von ssh ist hinfällig
        self.question = self.question.take().filter(|q| *q == TermQuestion::User);
        self.reply = None;
        self.phase = Phase::Ended { shell, clean, text: text.clone() };
        TermStep::Ended { clean, text }
    }

    /// Grund, warum die Mitschrift nicht geschrieben wird, einmal je Verbindung (nie Inhalt).
    pub fn take_transcript_error(&mut self) -> Option<String> {
        if self.transcript_told {
            return None;
        }
        let why = self.transcript_error.clone().or_else(|| self.failure.as_ref().and_then(|f| f.lock().unwrap_or_else(|e| e.into_inner()).clone()))?;
        self.transcript_told = true;
        Some(tf("Die Mitschrift des Terminals wird nicht geschrieben: {}", "The terminal transcript is not written: {}", &[&why]))
    }

    /// Vom Benutzer geschlossen: ssh beenden, Temp-Datei des Schlüssels weg, offene Frage abgelehnt.
    /// Das Ende meldet der nächste `poll`. Die Shell bleibt, bis die Mitschrift fertig ist.
    pub fn close(&mut self) {
        if self.closed.is_some() {
            return;
        }
        self.closed = Some(false);
        self.question = None;
        self.reply = None;
        self.phase = match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Running(r) => {
                r.shell.kill();
                drop(r.key);
                Phase::Ended { shell: Some(r.shell), clean: true, text: None }
            }
            Phase::Ended { shell, clean, text } => Phase::Ended { shell, clean, text },
            // Starting: der Empfänger fällt weg, der Start-Thread räumt selbst auf
            _ => Phase::Ended { shell: None, clean: true, text: None },
        };
    }

    /// Im selben Tab neu verbinden, mit denselben Anmeldedaten und demselben Benutzer.
    pub fn reconnect(&mut self) {
        self.phase = Phase::Idle;
        self.serial = next_serial();
        self.closed = None;
        self.reply = None;
        self.desk = Desk::default();
        self.question = self.user.is_empty().then_some(TermQuestion::User);
        self.asked = None;
        self.transcript_told = false;
        self.failure = None;
        self.transcript_error = None;
        self.doomed = None;
        // Neue Shell: Größe neu an sie geben
        self.view = focused_view();
    }

    /// Foto (`REMOTEJECT_DIALOG=terminal`): eine laufende Sitzung ohne Prozess und ohne Netz, deren Shell
    /// aus festem Beispieltext gefüttert ist (Prompt, farbige Listing-Ausgabe, eine Markierung).
    pub fn demo(spec: &LaunchSpec, data_dir: &Path) -> Option<TermTab> {
        let mut tab = TermTab::pending(spec, data_dir)?;
        tab.question = None;
        let shell = Shell::demo(START_SIZE, DEMO_OUTPUT.as_bytes());
        tab.demo_select = true;
        tab.phase = Phase::Running(Started { shell, key: None, failure: None, transcript_error: None });
        Some(tab)
    }

    /// Läuft nicht und lässt sich nicht starten: der nächste `poll` meldet das Ende mit dieser
    /// Meldung, wie bei jedem anderen Fehler.
    pub fn fail(&mut self, text: String) {
        self.question = None;
        self.doomed = Some(text);
    }

    /// Ausgabe ist fertig verarbeitet, auch die Mitschrift (Programmende wartet darauf).
    pub fn finished(&self) -> bool {
        self.shell().is_none_or(|s| s.state() != ShellState::Running)
    }

    pub fn shell(&self) -> Option<&Shell> {
        match &self.phase {
            Phase::Running(r) => Some(&r.shell),
            Phase::Ended { shell, .. } => shell.as_ref(),
            _ => None,
        }
    }

    pub fn running(&self) -> bool {
        matches!(self.phase, Phase::Running(_))
    }

    /// Meldung zum Ende mit Fehler, für den Tab
    pub fn failure_text(&self) -> Option<&str> {
        match &self.phase {
            Phase::Ended { clean: false, text, .. } if self.closed.is_none() => Some(text.as_deref().unwrap_or("")),
            _ => None,
        }
    }

    /// Zeichnet das Terminal in `rect` und gibt ihm die Eingaben dieses Bildes. `None` ohne Shell.
    pub fn show(&mut self, ui: &mut egui::Ui, rect: egui::Rect) -> Option<egui::Response> {
        let shell = match &self.phase {
            Phase::Running(r) => &r.shell,
            Phase::Ended { shell: Some(s), .. } => s,
            _ => return None,
        };
        let r = super::view::show(ui, shell, &mut self.view, rect, &self.look);
        if std::mem::take(&mut self.demo_select) {
            use alacritty_terminal::index::Line;
            let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(5), Column(0)), Side::Left);
            sel.update(Point::new(Line(6), Column(30)), Side::Right);
            shell.term().selection = Some(sel);
            ui.ctx().request_repaint();
        }
        Some(r)
    }

    // ---- Kontextmenü des Tabs -------------------------------------------------

    pub fn has_selection(&self) -> bool {
        self.shell().is_some_and(|s| s.term().selection.as_ref().is_some_and(|sel| !sel.is_empty()))
    }

    /// Markierung kopieren (Zeilenenden wie unter Windows)
    pub fn copy(&self, ctx: &egui::Context) {
        let Some(shell) = self.shell() else { return };
        let text = shell.term().selection_to_string();
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            ctx.copy_text(text.replace("\r\n", "\n").replace('\n', "\r\n"));
        }
    }

    /// Alles markieren, samt Zurückscrollen
    pub fn select_all(&self) {
        let Some(shell) = self.shell() else { return };
        let mut term = shell.term();
        let (top, bottom, last) = (term.grid().topmost_line(), term.grid().bottommost_line(), term.grid().last_column());
        let mut sel = Selection::new(SelectionType::Simple, Point::new(top, Column(0)), Side::Left);
        sel.update(Point::new(bottom, last), Side::Right);
        term.selection = Some(sel);
    }

    /// Zurückscrollen leeren: was oben aus dem Bild gelaufen ist, ist weg
    pub fn clear_scrollback(&self) {
        let Some(shell) = self.shell() else { return };
        let mut term = shell.term();
        term.selection = None;
        term.grid_mut().clear_history();
    }

    /// Eingefügter Text kommt im nächsten Bild über die Ansicht, die dafür den Fokus holt
    pub fn want_focus(&mut self) {
        self.view.request_focus = true;
    }

    /// Frage von ssh im Test
    #[cfg(test)]
    pub fn ssh_asks(&self, ask: Ask) -> mpsc::Receiver<Zeroizing<String>> {
        self.desk.put(ask)
    }

    /// Tests: Pfad der Temp-Datei des Schlüssels
    #[cfg(test)]
    pub fn key_path(&self) -> Option<PathBuf> {
        match &self.phase {
            Phase::Running(r) => r.key.as_ref().map(|k| k.path().to_path_buf()),
            _ => None,
        }
    }

    /// Tests: Passphrase, mit der ssh die Schlüsseldatei öffnet
    #[cfg(test)]
    pub fn key_passphrase(&self) -> Option<Zeroizing<String>> {
        match &self.phase {
            Phase::Running(r) => r.key.as_ref().map(KeyFile::passphrase),
            _ => None,
        }
    }
}

impl crate::dialogs::vnc::SshAsker for TermTab {
    fn ssh_ask(&self) -> Option<&Ask> {
        match &self.question {
            Some(TermQuestion::Ssh(a)) => Some(a),
            _ => None,
        }
    }

    fn answer_ssh(&mut self, text: &str) {
        TermTab::answer_ssh(self, text)
    }
}

/// So lange nach der beantworteten Frage nach der Passphrase verschwindet ein Temp-Schlüssel. ssh
/// liest ihn nach der Antwort noch einmal (entschlüsseln), danach nicht mehr.
const KEY_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Start-Thread: Mitschrift, Schlüssel (`.ppk` umgewandelt, vor dem Bau der Befehlszeile),
/// Befehlszeile, ssh. Die Mitschrift zuerst: liegt der Datenordner auf einem langsamen
/// Netzlaufwerk, wartet so nicht der Schlüssel auf dem Datenträger. Scheitert der Start, verschwindet
/// die angefangene Mitschrift (nur die Kopfzeile) wieder.
fn launch(o: Order) -> Result<Started, String> {
    let (transcript, transcript_error) = match &o.transcript {
        Some((dir, name)) => match Transcript::open(dir, name, &o.login.user, &o.login.host, std::time::SystemTime::now()) {
            Ok(tr) => (Some(tr), None),
            Err(e) => (None, Some(e.to_string())),
        },
        None => (None, None),
    };
    let failure = transcript.as_ref().map(Transcript::failure);
    let begun = transcript.as_ref().map(|t| t.path().to_path_buf());
    match start_ssh(o, transcript) {
        Ok((shell, key)) => Ok(Started { shell, key, failure, transcript_error }),
        Err(e) => {
            if let Some(p) = begun {
                let _ = std::fs::remove_file(p);
            }
            Err(e)
        }
    }
}

fn start_ssh(o: Order, transcript: Option<Transcript>) -> Result<(Shell, Option<KeyFile>), String> {
    let key = key_for_ssh(&o.extra, &o.passphrase)?;
    let mut login = o.login;
    login.key_file = key.as_ref().map(|k| k.path().display().to_string()).unwrap_or_default();
    let args = login.args()?;
    #[cfg(test)]
    let args = [o.first.clone(), args].concat();
    #[cfg(test)]
    {
        *o.launched.lock().unwrap() = Some(args.clone());
    }
    #[cfg(test)]
    let (exe, args) = match o.program {
        Some(p) => p,
        None => (ssh_ready()?, args),
    };
    #[cfg(not(test))]
    let exe = ssh_ready()?;
    // Mit Schlüssel beantwortet das Hinterlegte nur die Frage nach der Passphrase, nie die
    // Kennwortfrage des Servers: die Passphrase geht nie an den Server
    let askpass = match &key {
        Some(k) => Askpass {
            password: Zeroizing::default(),
            key_file: login.key_file.clone(),
            passphrase: k.passphrase(),
            forget_key: k.is_temp().then_some(KEY_GRACE),
            desk: o.desk,
        },
        None => Askpass { password: o.password, key_file: String::new(), passphrase: Zeroizing::default(), forget_key: None, desk: o.desk },
    };
    let shell = Shell::start(&exe, args, askpass, START_SIZE, crate::web::wake, transcript)?;
    Ok((shell, key))
}

/// Text im Terminal samt Zurückscrollen
fn screen_text(shell: &Shell) -> String {
    let term = shell.term();
    let g = term.grid();
    term.bounds_to_string(Point::new(g.topmost_line(), Column(0)), Point::new(g.bottommost_line(), g.last_column()))
}

/// Das Ende der Ausgabe, wenn ssh mit einer Absage aufhört. Endet es anders (Netz weg), sagen
/// ähnliche Zeilen weiter oben nichts: die stammen etwa von einem ssh in der Sitzung.
fn last_words(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    let last = lines.last()?;
    let refused = last.contains("Permission denied (") || last.contains("Host key verification failed");
    // Reicht für die Warnkästen von ssh samt drei Kennwortfragen
    refused.then(|| lines[lines.len().saturating_sub(25)..].join("\n"))
}

/// Allgemeine Meldung, wenn ssh mit Fehler endet
fn ended_with(code: u32) -> String {
    if code == 255 {
        t(
            "ssh hat die Verbindung mit einem Fehler beendet. Was ssh dazu meldet, steht im Terminal.",
            "ssh ended the connection with an error. What ssh reports about it is shown in the terminal.",
        )
        .into()
    } else {
        tf("Die Sitzung endete mit Code {}.", "The session ended with code {}.", &[&code.to_string()])
    }
}

/// Verständliche Meldung zu bekannten Fehlern von ssh, aus dem, was im Terminal steht.
fn explain(screen: &str, key: &str) -> Option<String> {
    let has = |s: &str| screen.contains(s);
    if has("UNPROTECTED PRIVATE KEY FILE") || has("bad permissions") {
        return Some(tf(
            "ssh.exe verweigert die Schlüsseldatei {}, weil auch andere Benutzer sie lesen dürfen. In den Eigenschaften der Datei (Sicherheit) die Vererbung deaktivieren und nur dem eigenen Benutzer Zugriff lassen, oder den Schlüssel in die Datenbank einbetten.",
            "ssh.exe refuses the key file {} because other users may read it too. In the file properties (Security) disable inheritance and leave access to the own user only, or embed the key in the database.",
            &[key],
        ));
    }
    if has("invalid format") && has("Load key") {
        return Some(tf(
            "ssh.exe kann die Schlüsseldatei {} nicht lesen (unbekanntes Format).",
            "ssh.exe cannot read the key file {} (unknown format).",
            &[key],
        ));
    }
    if has("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        return Some(
            t(
                "Der Server weist sich mit einem anderen Schlüssel aus als beim letzten Mal. Das kann ein Angriff sein oder ein neu aufgesetzter Server. Erst klären, dann den alten Eintrag aus der known_hosts dieses Windows-Benutzers entfernen.",
                "The server identifies itself with a different key than last time. This may be an attack or a reinstalled server. Clarify first, then remove the old entry from the known_hosts of this Windows user.",
            )
            .into(),
        );
    }
    if has("Permission denied (") {
        return Some(t("Der SSH-Server hat die Anmeldung abgelehnt.", "The SSH server refused the sign-in.").into());
    }
    None
}

/// Beispielausgabe für das Foto (`TermTab::demo`): Prompt, farbiges `ls -l`, Prompt mit Cursor
const DEMO_OUTPUT: &str = concat!(
    "Last login: Mon Dec 21 08:14:02 2026 from 10.0.0.12\r\n",
    "\x1b[1;32madmin@srv-linux01\x1b[0m:\x1b[1;34m~\x1b[0m$ uname -sr\r\n",
    "Linux 6.8.0-49-generic\r\n",
    "\x1b[1;32madmin@srv-linux01\x1b[0m:\x1b[1;34m~\x1b[0m$ ls -l\r\n",
    "total 24\r\n",
    "drwxr-xr-x 2 admin admin 4096 Dec 20 17:02 \x1b[1;34mbackup\x1b[0m\r\n",
    "-rwxr-xr-x 1 admin admin  812 Dec 18 09:41 \x1b[1;32mdeploy.sh\x1b[0m\r\n",
    "drwxr-xr-x 4 admin admin 4096 Dec 12 11:30 \x1b[1;34mdocker\x1b[0m\r\n",
    "lrwxrwxrwx 1 admin admin   11 Nov 30 14:05 \x1b[1;36mlogs\x1b[0m -> /var/log/app\r\n",
    "-rw-r--r-- 1 admin admin 1530 Dec 21 07:55 notes.txt\r\n",
    "-rw-r--r-- 1 admin admin 9120 Dec 19 22:13 \x1b[1;31mrelease.tar.gz\x1b[0m\r\n",
    "\x1b[1;32madmin@srv-linux01\x1b[0m:\x1b[1;34m~\x1b[0m$ "
);

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::model::*;
    use std::time::{Duration, Instant};

    pub fn spec(user: &str) -> LaunchSpec {
        LaunchSpec {
            conn_id: "c1".into(),
            name: "Linux".into(),
            host: "srv1".into(),
            protocol: Protocol::Putty,
            settings: ProtoSettings::Putty(PuttySettings::default()),
            username: user.into(),
            password: "geheim".into(),
            domain: String::new(),
            cred_extra: CredentialExtra::default(),
            tab_size: (800, 600),
            rdp_cfg: RdpConfig::default(),
            vnc_cfg: VncConfig::default(),
            putty_cfg: PuttyConfig::default(),
            hyperv_vm: None,
            mac: String::new(),
            description: String::new(),
            extra: Vec::new(),
            conn_extra: Vec::new(),
            has_cred: true,
            may_reveal: false,
            start_dir: String::new(),
        }
    }

    pub fn system(exe: &str) -> PathBuf {
        PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32").join(exe)
    }

    /// `cmd.exe` mit diesen Argumenten statt ssh
    pub fn cmd(tab: &mut TermTab, args: &[&str]) {
        tab.program = Some((system("cmd.exe"), args.iter().map(|a| a.to_string()).collect()));
    }

    /// `poll` bis zum ersten Schritt
    pub fn steps(tab: &mut TermTab) -> Vec<TermStep> {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let s = tab.poll();
            if !s.is_empty() {
                return s;
            }
            assert!(Instant::now() < until, "kein Schritt");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn data() -> PathBuf {
        std::env::temp_dir().join(format!("rdpm-term-tab-{}", std::process::id()))
    }

    #[test]
    fn only_builtin_putty() {
        assert!(TermTab::pending(&spec("root"), &data()).is_some());
        let mut s = spec("root");
        s.settings = ProtoSettings::Putty(PuttySettings { builtin: Some(false), ..Default::default() });
        assert!(TermTab::pending(&s, &data()).is_none());
        s.settings = ProtoSettings::Vnc(VncSettings::default());
        assert!(TermTab::pending(&s, &data()).is_none());
    }

    /// Ohne Benutzer: erst die Frage, nichts startet; danach `-l root`
    #[test]
    fn empty_user_asks_first() {
        let mut tab = TermTab::pending(&spec(""), &data()).unwrap();
        cmd(&mut tab, &["/c", "exit", "0"]);
        assert_eq!(tab.question(), Some(&TermQuestion::User));
        for _ in 0..5 {
            assert!(tab.poll().is_empty());
        }
        assert!(tab.launched.lock().unwrap().is_none(), "nichts gestartet");
        tab.set_user(" root ");
        assert!(tab.question().is_none());
        assert_eq!(steps(&mut tab), vec![TermStep::Connected]);
        let args = tab.launched.lock().unwrap().clone().expect("gestartet");
        assert!(args.windows(2).any(|w| w == ["-l", "root"]), "{args:?}");
        assert_eq!(&args[args.len() - 2..], ["--", "srv1"]);
        assert_eq!(steps(&mut tab), vec![TermStep::Ended { clean: true, text: None }]);
    }

    #[test]
    fn failed_exit_has_text() {
        let mut tab = TermTab::pending(&spec("root"), &data()).unwrap();
        cmd(&mut tab, &["/c", "exit", "255"]);
        assert_eq!(steps(&mut tab), vec![TermStep::Connected]);
        let Some(TermStep::Ended { clean: false, text: Some(text) }) = steps(&mut tab).pop() else { panic!("Ende mit Fehler") };
        assert!(text.contains("ssh"), "{text}");
        assert_eq!(tab.failure_text(), Some(text.as_str()));
        assert!(tab.shell().is_some(), "das letzte Bild bleibt");
        // Neu verbinden: wieder von vorn, ohne erneute Frage nach dem Benutzer
        cmd(&mut tab, &["/c", "exit", "0"]);
        tab.reconnect();
        assert!(tab.failure_text().is_none() && tab.question().is_none());
        assert_eq!(steps(&mut tab), vec![TermStep::Connected]);
    }

    /// Eine fehlende Schlüsseldatei meldet sich, bevor ssh startet
    #[test]
    fn missing_key_file_is_reported_before_ssh() {
        let mut s = spec("root");
        s.cred_extra.ssh_key = data().join("gibt-es-nicht").display().to_string();
        let mut tab = TermTab::pending(&s, &data()).unwrap();
        cmd(&mut tab, &["/c", "exit", "0"]);
        let Some(TermStep::Ended { clean: false, text: Some(text) }) = steps(&mut tab).pop() else { panic!("Ende mit Fehler") };
        assert!(text.contains("gibt-es-nicht") && !text.contains("geheim"), "{text}");
        assert!(tab.launched.lock().unwrap().is_none(), "ssh nicht gestartet");
    }

    fn testkey(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("term").join("testkeys").join(name)
    }

    /// Eingebetteter `.ppk`: die Temp-Datei ist verschlüsselt, die Einmal-Passphrase steht weder in
    /// der Befehlszeile noch im Terminal noch in der Meldung zum Ende
    #[test]
    fn one_time_passphrase_stays_secret() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = data().join("einmal");
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("REMOTEJECT_DATA", &dir);
        let mut s = spec("root");
        let bytes = std::fs::read(testkey("ed25519.ppk")).unwrap();
        s.cred_extra = CredentialExtra { ssh_key_embedded: true, ssh_key_data: crate::app::base64_encode(&bytes), ssh_key: "id.ppk".into(), ..Default::default() };
        let mut tab = TermTab::pending(&s, &dir).unwrap();
        cmd(&mut tab, &[]);
        assert_eq!(steps(&mut tab), vec![TermStep::Connected]);
        let pass = tab.key_passphrase().expect("Schlüssel");
        let temp = tab.key_path().unwrap();
        let on_disk = ssh_key::PrivateKey::from_openssh(std::fs::read_to_string(&temp).unwrap()).unwrap();
        assert!(on_disk.is_encrypted(), "Temp-Datei im Klartext");
        assert!(on_disk.decrypt(pass.as_bytes()).is_ok());
        let args = tab.launched.lock().unwrap().clone().unwrap();
        assert!(!args.iter().any(|a| a.contains(pass.as_str())), "Passphrase in der Befehlszeile");
        tab.shell().unwrap().write(b"exit 255\r");
        let Some(TermStep::Ended { clean: false, text: Some(text) }) = steps(&mut tab).pop() else { panic!("Ende mit Fehler") };
        let screen = screen_text(tab.shell().unwrap());
        assert!(!text.contains(pass.as_str()) && !screen.contains(pass.as_str()), "Passphrase in Meldung oder Terminal");
        assert!(!temp.exists(), "Temp-Datei nach dem Ende weg");
        std::env::remove_var("REMOTEJECT_DATA");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Mit Schlüsseldatei ist die Passphrase das hinterlegte Kennwort ohne angehängten OTP-Code
    #[test]
    fn key_passphrase_is_password_without_otp() {
        let dir = data().join("otp-key");
        std::fs::create_dir_all(&dir).unwrap();
        let key = ssh_key::PrivateKey::from_openssh(std::fs::read_to_string(testkey("ed25519.openssh")).unwrap()).unwrap();
        let kdf = ssh_key::Kdf::Bcrypt { salt: vec![3u8; 16], rounds: 4 };
        let text = key.encrypt_with(ssh_key::Cipher::Aes256Ctr, kdf, 1, "geheim").unwrap().to_openssh(ssh_key::LineEnding::LF).unwrap();
        let path = dir.join("id_ed25519");
        std::fs::write(&path, text.as_bytes()).unwrap();
        let mut s = spec("root");
        s.cred_extra = CredentialExtra { ssh_key: path.display().to_string(), otp_secret: "JBSWY3DPEHPK3PXP".into(), otp_mode: crate::otp::MODE_AFTER_PASSWORD, ..Default::default() };
        assert_ne!(s.login().1, "geheim", "OTP-Code hängt am Kennwort");
        let mut tab = TermTab::pending(&s, &dir).unwrap();
        cmd(&mut tab, &[]);
        assert_eq!(steps(&mut tab), vec![TermStep::Connected]);
        assert_eq!(tab.key_passphrase().as_deref().map(String::as_str), Some("geheim"));
        tab.close();
    }

    #[test]
    fn old_output_is_no_diagnosis() {
        let nested = "$ ssh srv2\nroot@srv2: Permission denied (publickey).\n$ uptime\n 10:00 up 3 days\n";
        for end in ["client_loop: send disconnect: Connection reset", "Connection to srv1 closed by remote host."] {
            assert_eq!(last_words(&format!("{nested}{end}\n\n")), None, "{end}");
        }
        assert_eq!(last_words(""), None);
        let key = "@  WARNING: UNPROTECTED PRIVATE KEY FILE!  @\nLoad key \"C:\\k\\x\": bad permissions\nroot@srv1: Permission denied (publickey).\n\n";
        assert!(last_words(key).and_then(|s| explain(&s, "id_ed25519")).is_some_and(|t| t.contains("Vererbung")));
        // Weit zurückliegendes zählt auch bei einer Absage nicht
        let far = format!("REMOTE HOST IDENTIFICATION HAS CHANGED\n{}root@srv1: Permission denied (publickey).", "x\n".repeat(40));
        assert!(last_words(&far).and_then(|s| explain(&s, "k")).is_some_and(|t| !t.contains("known_hosts")));
        let changed = "@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.";
        assert!(last_words(changed).and_then(|s| explain(&s, "k")).is_some_and(|t| t.contains("known_hosts")));
    }

    #[test]
    fn known_ssh_errors_are_explained() {
        let key = "C:\\k\\id_ed25519";
        let perm = "@@@@@\r\n@         WARNING: UNPROTECTED PRIVATE KEY FILE!          @\r\nPermissions for 'C:\\k\\id_ed25519' are too open.";
        assert!(explain(perm, key).is_some_and(|t| t.contains(key) && t.contains("Vererbung")));
        assert!(explain("Load key \"C:\\k\\x\": invalid format", key).is_some());
        assert!(explain("root@srv1: Permission denied (publickey,password).", key).is_some());
        assert!(explain("ssh: Could not resolve hostname srv1", key).is_none());
        assert!(ended_with(255).contains("Terminal") && ended_with(2).contains('2'));
    }

    /// Fragen von ssh: Frage steht an, die Antwort geht zurück, das Ende macht sie hinfällig
    #[test]
    fn ssh_question_and_answer() {
        let mut tab = TermTab::pending(&spec("root"), &data()).unwrap();
        cmd(&mut tab, &[]);
        assert_eq!(steps(&mut tab), vec![TermStep::Connected]);
        let ask = Ask { kind: crate::vnc::ssh::AskKind::Secret, text: "root@srv1's password:".into(), again: false };
        let rx = tab.ssh_asks(ask.clone());
        tab.poll();
        assert_eq!(tab.question(), Some(&TermQuestion::Ssh(ask.clone())));
        tab.answer_ssh("pw");
        assert_eq!(rx.recv().unwrap().as_str(), "pw");
        let rx = tab.ssh_asks(ask);
        tab.poll();
        tab.close();
        assert!(tab.question().is_none() && rx.recv().is_err(), "abgelehnt");
        assert_eq!(tab.poll(), vec![TermStep::Ended { clean: true, text: None }]);
        assert!(tab.poll().is_empty());
        let until = Instant::now() + Duration::from_secs(10);
        while !tab.finished() {
            assert!(Instant::now() < until, "endet nicht");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `fail` (kein ssh.exe, kein PuTTY): der erste `poll` meldet das Ende wie jeder andere Fehler
    #[test]
    fn fail_ends_on_first_poll() {
        let mut tab = TermTab::pending(&spec("root"), &data()).unwrap();
        tab.fail("ssh.exe fehlt".into());
        assert_eq!(tab.poll(), vec![TermStep::Ended { clean: false, text: Some("ssh.exe fehlt".into()) }]);
        assert!(tab.poll().is_empty(), "einmal");
        assert_eq!(tab.failure_text(), Some("ssh.exe fehlt"));
        assert!(tab.launched.lock().unwrap().is_none(), "nichts gestartet");
    }

    fn with_transcript(dir: &Path) -> TermTab {
        let mut s = spec("root");
        s.settings = ProtoSettings::Putty(PuttySettings { transcript: true, ..Default::default() });
        TermTab::pending(&s, dir).unwrap()
    }

    /// Ein Schreibfehler beim letzten Schreiben steht erst nach dem Ende fest: er wird trotzdem gemeldet
    #[test]
    fn transcript_failure_at_end_is_reported() {
        let dir = data().join("mitschrift-ende");
        let mut tab = with_transcript(&dir);
        cmd(&mut tab, &["/c", "exit", "0"]);
        assert_eq!(steps(&mut tab), vec![TermStep::Connected]);
        assert!(tab.take_transcript_error().is_none());
        let until = Instant::now() + Duration::from_secs(20);
        while tab.shell().unwrap().state() == ShellState::Running {
            assert!(Instant::now() < until, "endet nicht");
            std::thread::sleep(Duration::from_millis(20));
        }
        // Wie ein Fehler in `Transcript::finish`, bevor die Pumpe das Ende meldet
        *tab.failure.as_ref().expect("Mitschrift").lock().unwrap() = Some("Datenträger voll".into());
        assert_eq!(tab.poll(), vec![TermStep::Ended { clean: true, text: None }]);
        let why = tab.take_transcript_error().expect("gemeldet");
        assert!(why.contains("Datenträger voll"), "{why}");
        assert!(tab.take_transcript_error().is_none(), "einmal");
        // Auch nach dem Schließen
        tab.reconnect();
        assert_eq!(steps(&mut tab), vec![TermStep::Connected]);
        *tab.failure.as_ref().expect("Mitschrift").lock().unwrap() = Some("Netz weg".into());
        tab.close();
        assert!(tab.take_transcript_error().is_some_and(|w| w.contains("Netz weg")));
    }

    /// Die Mitschrift entsteht vor dem Schlüssel; scheitert danach der Start, bleibt keine leere
    /// Mitschrift zurück
    #[test]
    fn failed_start_leaves_no_transcript() {
        let dir = data().join("mitschrift-fehlstart");
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = spec("root");
        s.settings = ProtoSettings::Putty(PuttySettings { transcript: true, ..Default::default() });
        s.cred_extra.ssh_key = dir.join("gibt-es-nicht").display().to_string();
        let mut tab = TermTab::pending(&s, &dir).unwrap();
        cmd(&mut tab, &["/c", "exit", "0"]);
        let Some(TermStep::Ended { clean: false, text: Some(_) }) = steps(&mut tab).pop() else { panic!("Ende mit Fehler") };
        let logs: Vec<_> = walk(&dir.join("terminal"));
        assert!(dir.join("terminal").is_dir(), "Mitschrift wurde zuerst angelegt");
        assert!(logs.is_empty(), "{logs:?}");
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
        rd.flatten().flat_map(|e| if e.path().is_dir() { walk(&e.path()) } else { vec![e.path()] }).collect()
    }

    /// Die Mitschrift lässt sich nicht anlegen: die Sitzung läuft, der Grund wird einmal gemeldet
    #[test]
    fn transcript_open_error_is_reported() {
        let file = data().join("kein-ordner");
        std::fs::create_dir_all(data()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        let mut tab = with_transcript(&file);
        cmd(&mut tab, &["/c", "exit", "0"]);
        assert_eq!(steps(&mut tab), vec![TermStep::Connected]);
        assert!(tab.take_transcript_error().is_some());
        assert!(tab.take_transcript_error().is_none());
    }
}
