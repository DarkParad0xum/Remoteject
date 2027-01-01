//! Das Fenster: oben Zustand mit Start, Stopp und Neustart, links die Seiten, rechts die Felder, unten Speichern.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui::{vec2, Align, Layout, RichText, Ui, ViewportCommand};
use frameject::about::{About, Facts};
use frameject::dialog::{self, Answer, Message};
use frameject::i18n::{lang, t, tf, Lang};
use frameject::look::Art;
use frameject::menu::{item, submenu, Item};
use frameject::settings::{self, section, TreeRow, TreeWidth};
use frameject::shot::Shot;
use frameject::titlebar::{size_lock, TitleBar};
use frameject::ui::{self, icon_button, Mark};
use frameject::window::{self, WindowApp, WindowOptions};
use frameject::{fonts, textmenu, view};

use crate::control::{read_log, Action, Status, Target};
use crate::form::{self, Form, Problem};
use crate::host;
use crate::prefs::{self, Prefs};

const PAGES: usize = 6;
const LOG_PAGE: usize = 5;
/// Breite der Beschriftungen vor den Feldern
const LABEL: f32 = 210.0;
const FIELD: f32 = 300.0;

pub fn name() -> &'static str {
    t("Remoteject-Server-Verwaltung", "Remoteject Server Manager")
}

/// Was der Hintergrund regelmäßig nachsieht.
#[derive(Clone, PartialEq)]
struct Seen {
    status: Status,
    fingerprint: Option<String>,
    setup_code: Option<String>,
    log: String,
}

/// Wonach der Hintergrund sehen soll, und was er gesehen hat.
struct Shared {
    form: Form,
    /// Welches Log zu sehen ist: `None`, `Some(false)` Start und Fehler, `Some(true)` Anmeldungen
    log: Option<bool>,
    seen: Seen,
    /// Läuft gerade eine Aktion, und wie die letzte ausging
    busy: Option<Action>,
    done: Option<(Action, Result<(), String>)>,
    /// Das Fenster soll nach vorn
    show: bool,
    quit: bool,
}

enum Then {
    Nothing,
    Save(Option<Action>),
    Discard,
    Quit,
}

struct App {
    target: Target,
    prefs: Prefs,
    hwnd: isize,
    title_bar: TitleBar,
    form: Form,
    /// Stand der Datei, als sie zuletzt gelesen oder geschrieben wurde
    saved: Form,
    /// Die conf lässt sich nicht lesen
    broken: Option<String>,
    problems: BTreeMap<&'static str, Problem>,
    checked: Option<Form>,
    /// Gespeichert, aber der laufende Server kennt es noch nicht
    restart_needed: bool,
    status: String,
    page: usize,
    sign_ins: bool,
    show_code: bool,
    /// Ist das Symbol im Infobereich an? `None`: ohne Wirt lässt es sich nicht umschalten
    tray: Option<bool>,
    shared: Arc<Mutex<Shared>>,
    about: bool,
    about_dialog: About,
    message: Option<(Message, Then)>,
    quit: bool,
    /// Soll zugehen, sobald die laufende Aktion fertig ist: mitten im Neustart bliebe der Server sonst unten
    closing: bool,
    shot: Option<Shot>,
}

fn icon() -> egui::IconData {
    let img = image::load_from_memory(crate::LOGO).expect("Programmsymbol").into_rgba8();
    egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() }
}

pub fn run(target: Target, prefs: Prefs, shot: Option<Shot>, page: usize, open: &str) -> Result<(), String> {
    if shot.is_none() {
        frameject::crash::install(concat!("Remoteject-Server-Manager ", env!("CARGO_PKG_VERSION")), &prefs::dir(&target).join("crashes"));
    }
    let options = WindowOptions {
        title: name().into(),
        size: [860.0, 560.0],
        min_size: [640.0, 420.0],
        place: prefs.place,
        maximized: prefs.maximized,
        text_size: prefs.size,
        icon: Some(icon()),
        screenshot_mode: shot.is_some(),
        dark: Some(prefs.look.palette().dark),
        ..Default::default()
    };
    window::run(options, move |ctx, hwnd| {
        fonts::install(ctx, &prefs.font);
        prefs.look.apply(ctx);
        let mut app = App::new(hwnd, target, prefs, shot, page);
        app.open(open);
        app.watch(ctx);
        Box::new(app)
    })
}

impl App {
    fn new(hwnd: isize, target: Target, prefs: Prefs, shot: Option<Shot>, page: usize) -> App {
        let (form, broken) = match target.home.check_owner().and_then(|_| target.home.text()) {
            _ if target.sample => (sample_form(), None),
            Ok(text) => (Form::read(&text.unwrap_or_default()), None),
            Err(e) => (Form::read(""), Some(e)),
        };
        let seen = if target.sample { sample_seen() } else { Seen { status: target.status(), fingerprint: None, setup_code: None, log: String::new() } };
        let mut app = App {
            tray: if target.sample { Some(true) } else { host::icon_shown(&target) },
            shared: Arc::new(Mutex::new(Shared { form: form.clone(), log: None, seen, busy: None, done: None, show: false, quit: false })),
            saved: form.clone(),
            form,
            broken,
            target,
            prefs,
            hwnd,
            title_bar: TitleBar::new(hwnd, icon()),
            problems: BTreeMap::new(),
            checked: None,
            restart_needed: false,
            status: String::new(),
            page: page.min(PAGES - 1),
            sign_ins: false,
            show_code: false,
            about: false,
            about_dialog: About::new(icon()),
            message: None,
            quit: false,
            closing: false,
            shot,
        };
        if app.shot.is_none() {
            if let Some(c) = frameject::crash::take(&prefs::dir(&app.target).join("crashes")).pop() {
                let text = tf("Beim letzten Mal ist ein Fehler aufgetreten. Bericht: {}", "An error occurred last time. Report: {}", &[&c.path.display().to_string()]);
                app.message = Some((Message::error(name(), text), Then::Nothing));
            }
        }
        app
    }

    /// Dialog oder Zustand für ein Foto.
    fn open(&mut self, what: &str) {
        match what {
            "about" => self.about = true,
            "ask" => self.message = Some((warning(&[t("Hier steht, was zu bedenken ist.", "This is where the things to consider are listed.").into()]), Then::Nothing)),
            "problems" => {
                self.form.port = "99999".into();
                *self.form.field(form::PER_IP) = "5000".into();
                *self.form.field(form::PROXY) = "proxy, 172.16.0.0/12".into();
                *self.form.field(form::KEEP) = "viele".into();
                *self.form.field(form::INIT_TOKEN) = "kurz".into();
                *self.form.field(form::TLS) = "files".into();
            }
            _ => {}
        }
    }

    /// Sieht im Hintergrund nach dem Server und meldet jede Änderung an das Fenster.
    fn watch(&self, ctx: &egui::Context) {
        if self.target.sample {
            return;
        }
        let (shared, target, wake) = (self.shared.clone(), self.target.clone(), ctx.clone());
        std::thread::spawn(move || loop {
            let (form, log) = {
                let s = shared.lock().unwrap_or_else(|p| p.into_inner());
                (target.effective(&s.form), s.log)
            };
            let data = target.home.data(form.get(form::DATA));
            let fixed = Some(form.get(form::INIT_TOKEN).to_string()).filter(|c| !c.is_empty());
            let seen = Seen {
                status: target.status(),
                fingerprint: form.fingerprint(&target.home),
                setup_code: fixed.or_else(|| remoteject_server::stored_init_token(&data)),
                log: match log {
                    Some(true) => read_log(&data.join("server.log")),
                    Some(false) => read_log(&target.home.log()),
                    None => String::new(),
                },
            };
            let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
            if s.seen != seen && s.log == log {
                s.seen = seen;
                wake.request_repaint();
            }
            drop(s);
            std::thread::sleep(Duration::from_millis(700));
        });
        for (event, quit) in [(host::show_event(&self.target), false), (host::quit_event(&self.target), true)] {
            let Some(event) = event else { continue };
            let (shared, wake) = (self.shared.clone(), ctx.clone());
            std::thread::spawn(move || {
                while event.wait_forever() {
                    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
                    (s.show, s.quit) = (!quit, s.quit || quit);
                    drop(s);
                    wake.request_repaint();
                    if quit {
                        break;
                    }
                }
                if quit {
                    // Offen bis zum Ende des Prozesses: daran sieht `--quit`, dass er noch da ist. Hält ihn ein offener
                    // Auswahldialog auf, endet er hier, aber nie mitten in einer Aktion
                    std::mem::forget(event);
                    loop {
                        std::thread::sleep(Duration::from_secs(4));
                        if shared.lock().unwrap_or_else(|p| p.into_inner()).busy.is_none() {
                            std::process::exit(0);
                        }
                    }
                }
            });
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn act(&mut self, ctx: &egui::Context, action: Action) {
        {
            let mut s = self.lock();
            if s.busy.is_some() || self.target.sample {
                return;
            }
            s.busy = Some(action);
        }
        self.status.clear();
        let (shared, target, wake) = (self.shared.clone(), self.target.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = target.act(action);
            let status = target.status();
            let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
            (s.busy, s.done, s.seen.status) = (None, Some((action, result)), status);
            drop(s);
            wake.request_repaint();
        });
    }

    fn dirty(&self) -> bool {
        !self.form.changed(&self.saved).is_empty()
    }

    /// Nach jeder Änderung am Formular, nicht in jedem Bild: das Prüfen liest Zertifikate.
    fn check(&mut self) {
        if self.checked.as_ref() == Some(&self.form) {
            return;
        }
        let home = &self.target.home;
        self.problems = [form::LISTEN, form::HOSTNAME, form::CERT, form::KEY, form::KEEP, form::PER_IP, form::MAX_UPLOAD, form::INIT_TOKEN, form::DATA, form::PROXY, form::CLIENT].into_iter().filter_map(|k| Some((k, self.form.problem(k, home)?))).collect();
        self.checked = Some(self.form.clone());
    }

    /// Warum sich nicht speichern lässt.
    fn why_not(&self) -> Option<&'static str> {
        if self.broken.is_some() {
            Some(t("Die Einstellungsdatei ist nicht brauchbar, der Grund steht oben.", "The settings file is not usable, see the reason above."))
        } else if self.problems.values().any(|p| p.blocks) {
            Some(t("Ein Feld ist noch nicht richtig ausgefüllt.", "A field is not filled in correctly yet."))
        } else if !self.dirty() {
            Some(t("Es ist nichts geändert.", "Nothing has changed."))
        } else {
            None
        }
    }

    /// Speichern, vorher fragen, wenn es den PCs den Zugang nähme. `then`: danach starten oder neu starten.
    fn save(&mut self, ctx: &egui::Context, then: Option<Action>) {
        self.checked = None;
        self.check();
        if self.why_not().is_some() || self.target.sample {
            return;
        }
        let warnings = self.target.effective(&self.form).warnings(&self.target.effective(&self.saved), &self.target.home);
        if warnings.is_empty() {
            self.save_now(ctx, then);
        } else {
            self.message = Some((warning(&warnings), Then::Save(then)));
        }
    }

    fn save_now(&mut self, ctx: &egui::Context, then: Option<Action>) {
        let home = &self.target.home;
        // Frisch gelesen: was inzwischen von Hand dazukam, bleibt. Geschrieben wird in die vorhandene Datei, mit einer neuen
        // gingen Besitzer und Rechte verloren, und der Dienst nimmt nur eine mit dem richtigen Besitzer
        let written = home.check_owner().and_then(|_| home.text()).and_then(|text| {
            let text = self.form.write(&text.unwrap_or_else(|| home.template()), &self.saved);
            overwrite(&home.conf, text.as_bytes()).map_err(|e| e.to_string())?;
            Ok(Form::read(&text))
        });
        match written {
            Ok(form) => {
                let running = self.lock().seen.status == Status::Running;
                self.restart_needed |= running;
                (self.saved, self.form) = (form.clone(), form.clone());
                self.lock().form = form;
                self.status = t("Gespeichert", "Saved").into();
                if let Some(a) = then {
                    self.act(ctx, a);
                }
            }
            Err(e) => self.message = Some((Message::error(name(), tf("Das Speichern ist gescheitert: {}", "Saving failed: {}", &[&e])), Then::Nothing)),
        }
    }

    fn answer(&mut self, ctx: &egui::Context, answer: Answer, then: Then) {
        match then {
            _ if answer == Answer::No => {}
            Then::Nothing => {}
            Then::Save(a) => self.save_now(ctx, a),
            Then::Discard => self.form = self.saved.clone(),
            Then::Quit => {
                self.quit = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    /// Was "Speichern und ..." danach tut.
    fn follow_up(status: Status) -> (Action, &'static str) {
        if status == Status::Running {
            (Action::Restart, t("Speichern und neu starten", "Save and restart"))
        } else {
            (Action::Start, t("Speichern und starten", "Save and start"))
        }
    }

    fn menus(&mut self, ui: &mut Ui) {
        let (status, busy) = {
            let s = self.lock();
            (s.seen.status, s.busy.is_some())
        };
        ui.menu_button("Server", |ui| {
            for (action, icon, text) in actions() {
                if Item::new(icon, text).enabled(!busy && status.allows(action)).show(ui) {
                    self.act(ui.ctx(), action);
                }
            }
            ui.separator();
            if Item::new(Art::Disk, t("Speichern", "Save")).key(t("Strg+S", "Ctrl+S")).why(self.why_not()).show(ui) {
                self.save(ui.ctx(), None);
            }
            ui.separator();
            if item(ui, Art::Exit, t("Beenden", "Exit")) {
                ui.ctx().send_viewport_cmd(ViewportCommand::Close);
            }
        });
        ui.menu_button(t("Ansicht", "View"), |ui| {
            let before = self.prefs.clone();
            view::themes_menu(ui, &mut self.prefs.look);
            view::font_menu(ui, &mut self.prefs.font, &fonts::UI_FONTS);
            view::size_menu(ui, &mut self.prefs.size);
            submenu(ui, Art::Language, t("Sprache", "Language"), true, |ui| {
                for (l, text) in [(None, t("Wie Windows", "Same as Windows")), (Some(Lang::De), "Deutsch"), (Some(Lang::En), "English")] {
                    if item(ui, (self.prefs.lang == l).then_some(Art::Check), text) {
                        self.prefs.lang = l;
                    }
                }
            });
            if self.prefs != before {
                if self.prefs.font != before.font {
                    fonts::install(ui.ctx(), &self.prefs.font);
                }
                if self.prefs.lang != before.lang {
                    prefs::set_lang(self.prefs.lang);
                    self.checked = None;
                }
                self.keep_prefs();
            }
        });
        ui.menu_button(t("Hilfe", "Help"), |ui| {
            if item(ui, Art::Help, &tf("Über {}", "About {}", &[name()])) {
                self.about = true;
            }
        });
    }

    fn keep_prefs(&mut self) {
        if self.shot.is_some() {
            return;
        }
        if let Err(e) = self.prefs.save(&self.target) {
            self.status = tf("Das Aussehen ließ sich nicht merken: {}", "The appearance could not be remembered: {}", &[&e.to_string()]);
        }
    }

    /// Zeile mit Zustand und Knöpfen.
    fn head(&mut self, ui: &mut Ui) {
        let pal = frameject::theme::current(ui.ctx());
        let (status, busy) = {
            let s = self.lock();
            (s.seen.status, s.busy)
        };
        let status = match busy {
            Some(Action::Start) => Status::Starting,
            Some(Action::Stop | Action::Restart) if status != Status::Starting => Status::Stopping,
            _ => status,
        };
        ui::bar(ui, egui::Panel::top("head"), pal.toolbar, egui::Margin::symmetric(10, 8), |ui| {
            ui.horizontal(|ui| {
                let (mark, color) = match status {
                    Status::Running | Status::Foreign => (Mark::On, pal.ok),
                    Status::Starting | Status::Stopping => (Mark::Half, pal.warn),
                    Status::Stopped => (Mark::Off, pal.text_weak),
                    Status::Missing => (Mark::Bad, pal.danger),
                };
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 22.0), egui::Sense::hover());
                ui::paint_mark(ui.painter(), r.center(), 5.0, mark, color);
                ui.label(RichText::new(status.text()).font(frameject::theme::bold(15.0)));
                ui.add_space(6.0);
                let kind = if self.target.service { t("Windows-Dienst", "Windows service") } else { t("ohne Dienst", "no service") };
                ui.label(RichText::new(format!("{kind}, {}", self.target.effective(&self.saved).listen())).color(pal.text_weak));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (action, icon, text) in actions().into_iter().rev() {
                        if icon_button(ui, icon, text, busy.is_none() && status.allows(action)).clicked() {
                            self.act(ui.ctx(), action);
                        }
                    }
                });
            });
        });
    }

    /// Unten: was zu tun ist und die Knöpfe zum Speichern.
    fn foot(&mut self, ui: &mut Ui) {
        let pal = frameject::theme::current(ui.ctx());
        let (status, busy) = {
            let s = self.lock();
            (s.seen.status, s.busy.is_some())
        };
        ui::bar(ui, egui::Panel::bottom("foot"), pal.status, egui::Margin::symmetric(10, 7), |ui| {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (next, text) = App::follow_up(status);
                    let why = self.why_not().or(busy.then_some(t("Der Server startet oder hält gerade an.", "The server is starting or stopping.")));
                    let both = ui::why(icon_button(ui, Art::Refresh, text, why.is_none() && status != Status::Missing && status != Status::Foreign), why);
                    let save = ui::why(icon_button(ui, Art::Disk, t("Speichern", "Save"), why.is_none()), why);
                    let undo = icon_button(ui, Art::Undo, t("Verwerfen", "Discard"), self.dirty());
                    if both.clicked() {
                        self.save(ui.ctx(), Some(next));
                    } else if save.clicked() {
                        self.save(ui.ctx(), None);
                    } else if undo.clicked() {
                        self.message = Some((Message::ask(t("Verwerfen", "Discard"), t("Sollen alle ungespeicherten Änderungen weg?", "Drop all changes that are not saved yet?")).icon(Art::Undo), Then::Discard));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let (text, color) = if self.restart_needed && !busy {
                            (t("Gilt erst nach einem Neustart des Servers.", "Takes effect after the server is restarted."), pal.warn)
                        } else if self.dirty() {
                            (t("Geändert, noch nicht gespeichert", "Changed, not saved yet"), pal.text)
                        } else {
                            (self.status.as_str(), pal.text)
                        };
                        ui.add(egui::Label::new(RichText::new(text).color(color)).truncate());
                    });
                });
            });
        });
    }

    fn body(&mut self, ui: &mut Ui) {
        let pal = frameject::theme::current(ui.ctx());
        egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.bg).inner_margin(8)).show(ui, |ui| {
            let pages: [(Art, &str); PAGES] = [
                (Art::Overview, t("Übersicht", "Overview")),
                (Art::Network, t("Netzwerk", "Network")),
                (Art::Certificate, t("Zertifikat", "Certificate")),
                (Art::Database, t("Datenbanken", "Databases")),
                (Art::Gear, t("Allgemein", "General")),
                (Art::Logbook, "Log"),
            ];
            let mut width = TreeWidth::saved(self.prefs.tree_width);
            let (tree, page) = settings::split(ui, ui.max_rect(), 170.0, &mut width);
            self.prefs.tree_width = width.own;
            if width.changed {
                self.keep_prefs();
            }
            settings::tree(ui, tree, |ui| {
                for (i, (icon, title)) in pages.iter().enumerate() {
                    let bad = self.problems.iter().any(|(k, p)| p.blocks && page_of(k) == i);
                    let row = TreeRow { title, icon, indent: 0.0, selected: self.page == i, open: None };
                    if settings::tree_row_note(ui, &row, if bad { t("prüfen", "check") } else { "" }, pal.danger).0.clicked() {
                        self.page = i;
                        self.show_code = false;
                    }
                }
            });
            settings::page_frame(ui, page, pages[self.page].1, (self.page, self.sign_ins), |ui| {
                if let Some(e) = self.broken.clone() {
                    ui.label(RichText::new(e).color(pal.danger));
                    ui.add_space(6.0);
                }
                match self.page {
                    0 => self.overview(ui),
                    1 => self.network(ui),
                    2 => self.certificate(ui),
                    3 => self.databases(ui),
                    4 => self.general(ui),
                    _ => self.log(ui),
                }
            });
        });
    }

    fn overview(&mut self, ui: &mut Ui) {
        let seen = self.lock().seen.clone();
        let now = self.target.effective(&self.saved);
        section(ui, t("Verbinden", "Connecting"));
        let print = match &seen.fingerprint {
            Some(f) => f.clone(),
            None if now.get(form::TLS) == "off" => t("ohne TLS keiner", "none without TLS").into(),
            None => t("entsteht beim ersten Start", "created at the first start").into(),
        };
        fact(ui, t("Zertifikat-Fingerabdruck", "Certificate fingerprint"), &print, seen.fingerprint.as_deref());
        note(ui, t("Remoteject zeigt ihn beim ersten Verbinden, beide müssen gleich sein.", "Remoteject shows it at the first connection, both have to match."));
        let code = match &seen.setup_code {
            Some(_) if !self.show_code => "••••••••••••".to_string(),
            Some(c) => c.clone(),
            None => t("entsteht beim ersten Start", "created at the first start").into(),
        };
        line(ui, t("Einrichtungscode", "Setup code"), |ui| {
            ui.label(RichText::new(&code).monospace());
            if let Some(c) = &seen.setup_code {
                let text = if self.show_code { t("Verbergen", "Hide") } else { t("Anzeigen", "Show") };
                if icon_button(ui, Art::View, text, true).clicked() {
                    self.show_code ^= true;
                }
                copy_button(ui, c);
            }
        });
        note(ui, t("Nur zum Anlegen und Hochladen einer Datenbank.", "Only needed to create or upload a database."));
        section(ui, t("Dateien", "Files"));
        let home = &self.target.home;
        for (label, path) in [
            (t("Einstellungen", "Settings"), home.conf.clone()),
            (t("Datenordner", "Data folder"), if self.target.sample { home.folder.join("data") } else { home.data(now.get(form::DATA)) }),
            (t("Programm", "Program"), self.target.dir.clone()),
        ] {
            let path = path.display().to_string();
            fact(ui, label, &path, Some(&path));
        }
    }

    fn network(&mut self, ui: &mut Ui) {
        section(ui, t("Erreichbar unter", "Reachable at"));
        let (a0, p0) = remoteject_server::DEFAULT_LISTEN.rsplit_once(':').unwrap_or_default();
        line(ui, t("Adresse", "Address"), |ui| edit(ui, &mut self.form.address, a0, 180.0));
        line(ui, "Port", |ui| edit(ui, &mut self.form.port, p0, 80.0));
        self.hint(ui, form::LISTEN, t("0.0.0.0 heißt: auf allen Netzwerkkarten.", "0.0.0.0 means: on all network cards."));
        section(ui, t("Grenzen", "Limits"));
        self.input(ui, form::PER_IP, t("Verbindungen je IP-Adresse", "Connections per IP address"), 80.0, t("Gleichzeitig. Mehr nur, wenn sehr viele Benutzer über dieselbe Adresse kommen, etwa von einem Terminalserver.", "At the same time. More only if a lot of users share one address, for example a terminal server."));
        section(ui, "Reverse-Proxy");
        self.input(ui, form::PROXY, t("Vertrauenswürdige Adressen", "Trusted addresses"), FIELD, t("IP oder Netz, mehrere durch Komma. Nur von dort zählt X-Forwarded-For. Ohne Proxy leer lassen.", "IP or network, several separated by commas. X-Forwarded-For only counts from there. Leave empty without a proxy."));
    }

    fn certificate(&mut self, ui: &mut Ui) {
        section(ui, "TLS");
        let kinds = [
            (String::new(), t("Eigenes, selbst signiert", "Its own, self-signed")),
            ("files".into(), t("Zertifikat aus Dateien", "Certificate from files")),
            ("off".into(), t("Aus (Reverse-Proxy macht HTTPS)", "Off (reverse proxy does HTTPS)")),
        ];
        line(ui, t("Verschlüsselung", "Encryption"), |ui| {
            ui::combo(ui, "tls", FIELD, self.form.field(form::TLS), &kinds.map(|(v, text)| (v, text.to_string())));
        });
        match self.form.get(form::TLS) {
            "off" => self.hint(ui, form::TLS, t("Nie ohne Proxy benutzen, sonst geht alles unverschlüsselt durchs Netz.", "Never use this without a proxy, otherwise everything goes through the network unencrypted.")),
            "files" => {
                self.hint(ui, form::TLS, "");
                self.path(ui, form::CERT, t("Zertifikat (PEM)", "Certificate (PEM)"), false);
                self.path(ui, form::KEY, t("Schlüssel (PEM)", "Key (PEM)"), false);
                let fine = t("Zertifikat und Schlüssel passen zusammen.", "Certificate and key match.");
                self.hint(ui, form::CERT, fine);
                if self.target.service {
                    note(ui, t("Der Dienst läuft als LocalService und muss beide Dateien lesen können.", "The service runs as LocalService and has to be able to read both files."));
                }
            }
            _ => {
                self.hint(ui, form::TLS, "");
                self.input(ui, form::HOSTNAME, t("Name im Zertifikat", "Name in the certificate"), FIELD, t("Unter diesem Namen erreichen die PCs den Server. Zählt nur, wenn ein neues Zertifikat entsteht, das vorhandene bleibt.", "The name the PCs use to reach the server. Only counts when a new certificate is created, an existing one stays."));
            }
        }
    }

    fn databases(&mut self, ui: &mut Ui) {
        section(ui, t("Ablage", "Storage"));
        self.path(ui, form::DATA, t("Datenordner", "Data folder"), true);
        let rights = t("Ein eigener Ordner braucht Schreibrechte für LocalService. Vorhandene Datenbanken ziehen nicht mit um.", "A folder of your own needs write access for LocalService. Existing databases do not move along.");
        self.hint(ui, form::DATA, if self.target.service { rights } else { t("Vorhandene Datenbanken ziehen nicht mit um.", "Existing databases do not move along.") });
        self.input(ui, form::KEEP, t("Frühere Fassungen", "Previous versions"), 80.0, t("So viele der neuesten bleiben je Datenbank immer, dazu gestaffelt ältere. 0 hebt keine auf.", "This many of the latest are always kept per database, plus some older ones. 0 keeps none."));
        self.input(ui, form::MAX_UPLOAD, t("Größte neue Datenbank (MB)", "Largest new database (MB)"), 80.0, t("Eine vorhandene darf immer auf das Doppelte wachsen.", "An existing one can always grow to twice its size."));
        section(ui, t("Updates für die Programme", "Updates for the programs"));
        self.path(ui, form::CLIENT, t("Ordner mit den Dateien", "Folder with the files"), true);
        self.hint(ui, form::CLIENT, t("Leer: der Ordner client neben dem Server.", "Empty: the folder client next to the server."));
    }

    fn general(&mut self, ui: &mut Ui) {
        section(ui, "Server");
        let hint = t("leer: erzeugt", "empty: generated");
        line(ui, t("Fester Einrichtungscode", "Fixed setup code"), |ui| {
            ui::password_edit(ui, self.form.field(form::INIT_TOKEN), FIELD, true, Some(hint));
        });
        self.hint(ui, form::INIT_TOKEN, t("Leer erzeugt der Server einen, er steht auf der Seite Übersicht.", "If empty the server generates one, see the page Overview."));
        let langs = [(String::new(), t("Vorgabe", "Default")), ("de".into(), "Deutsch"), ("en".into(), "English")];
        line(ui, t("Sprache von Log und Meldungen", "Language of log and messages"), |ui| {
            ui::combo(ui, "lang", 160.0, self.form.field(form::LANG), &langs.map(|(v, text)| (v, text.to_string())));
        });
        self.hint(ui, form::LANG, "");
        section(ui, t("Diese Verwaltung", "This manager"));
        let mut on = self.tray.unwrap_or(false);
        if ui.add_enabled(self.tray.is_some(), egui::Checkbox::new(&mut on, t("Symbol im Infobereich anzeigen", "Show icon in the notification area"))).changed() {
            self.tray = if self.target.sample { Some(on) } else { host::show_icon(&self.target, on) };
        }
        ui.label(RichText::new(t("Gilt sofort und startet mit der Anmeldung an Windows. Über das Symbol lässt sich der Server starten und anhalten.", "Takes effect at once and starts when you sign in to Windows. The icon lets you start and stop the server.")).color(frameject::theme::current(ui.ctx()).text_weak).size(11.5));
    }

    fn log(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui::combo(ui, "log", 260.0, &mut self.sign_ins, &[(false, t("Start und Fehler", "Startup and errors").into()), (true, t("Anmeldungen und Änderungen", "Sign-ins and changes").into())]);
            let text = self.lock().seen.log.clone();
            copy_button(ui, &text);
        });
        let text = self.lock().seen.log.clone();
        if text.trim().is_empty() {
            ui.label(RichText::new(t("Noch nichts.", "Nothing yet.")).weak());
            return;
        }
        ui.add(egui::Label::new(RichText::new(newest_first(&text)).monospace().size(12.0)).wrap().selectable(true));
    }

    /// Feld mit Beschriftung davor und Erklärung oder Fehler darunter.
    fn input(&mut self, ui: &mut Ui, name: &'static str, label: &str, width: f32, hint: &str) {
        let standard = form::standard(name);
        line(ui, label, |ui| edit(ui, self.form.field(name), &standard, width));
        self.hint(ui, name, hint);
    }

    /// Wie `input`, mit einem Knopf zum Aussuchen; die Erklärung zeigt der Aufrufer.
    fn path(&mut self, ui: &mut Ui, name: &'static str, label: &str, folder: bool) {
        let standard = form::standard(name);
        let base = self.target.home.folder.clone();
        line(ui, label, |ui| {
            edit(ui, self.form.field(name), &standard, FIELD);
            if icon_button(ui, Art::Open, t("Auswählen...", "Browse..."), true).clicked() {
                let d = rfd::FileDialog::new().set_title(label).set_directory(base);
                if let Some(p) = if folder { d.pick_folder() } else { d.add_filter("PEM", &["pem", "crt", "cer", "key"]).add_filter("*.*", &["*"]).pick_file() } {
                    *self.form.field(name) = p.display().to_string();
                }
            }
        });
    }

    /// Unter einem Feld: was nicht stimmt, sonst die Erklärung. Dazu, wenn eine Umgebungsvariable den Wert überstimmt.
    fn hint(&self, ui: &mut Ui, name: &str, hint: &str) {
        let pal = frameject::theme::current(ui.ctx());
        match self.problems.get(name) {
            Some(p) => below(ui, &p.text, if p.blocks { pal.danger } else { pal.warn }),
            None if !hint.is_empty() => note(ui, hint),
            None => {}
        }
        if !self.target.service && remoteject_server::var(name).is_some() {
            below(ui, &tf("Die Umgebungsvariable {} geht vor.", "The environment variable {} takes precedence.", &[name]), pal.warn);
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let facts = Facts {
            // Der ganze Name passt dort nicht in die Zeile
            name: "Remoteject-Server".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            built: env!("BUILD_DATE").into(),
            lines: vec![t("Verwaltung für Windows", "Manager for Windows").into()],
            details: vec![self.target.home.conf.display().to_string()],
            licenses: include_str!("../LICENSES.txt").into(),
        };
        self.about_dialog.show(ctx, &mut self.about, &facts, |ui| {
            ui.add_space(24.0);
            let what = if self.target.service { t("Verwaltet den Windows-Dienst auf diesem PC.", "Manages the Windows service on this PC.") } else { t("Verwaltet den Server in diesem Ordner:", "Manages the server in this folder:") };
            ui.label(what);
            if !self.target.service {
                ui.label(self.target.dir.display().to_string());
            }
        });
        if let Some((m, then)) = self.message.take() {
            match m.show(ctx) {
                Some(a) => self.answer(ctx, a, then),
                None => self.message = Some((m, then)),
            }
        }
        dialog::block_behind(ctx);
    }
}

/// Schreibt in die vorhandene Datei. Scheitert das mittendrin, steht wieder das Alte darin, sonst liefe der Server beim nächsten
/// Start still mit Vorgaben.
fn overwrite(path: &std::path::Path, text: &[u8]) -> std::io::Result<()> {
    use std::io::{Seek, Write};
    let old = std::fs::read(path).unwrap_or_default();
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
    let mut put = |bytes: &[u8]| {
        f.rewind()?;
        f.write_all(bytes)?;
        f.set_len(bytes.len() as u64)?;
        f.sync_all()
    };
    put(text).inspect_err(|_| {
        let _ = put(&old);
    })
}

/// Neuestes oben, dann ist es ohne Rollen zu sehen. Die Zeilen eines Starts bleiben beieinander und in ihrer Reihenfolge.
fn newest_first(log: &str) -> String {
    let mut blocks: Vec<Vec<&str>> = vec![];
    let starts = log.lines().any(|l| l.starts_with("---- "));
    for l in log.lines() {
        match blocks.last_mut() {
            Some(b) if starts && !l.starts_with("---- ") => b.push(l),
            _ => blocks.push(vec![l]),
        }
    }
    blocks.iter().rev().flatten().take(400).copied().collect::<Vec<_>>().join("\n")
}

/// Auf welcher Seite eine Einstellung steht.
fn page_of(name: &str) -> usize {
    match name {
        form::LISTEN | form::PER_IP | form::PROXY => 1,
        form::HOSTNAME | form::CERT | form::KEY | form::TLS => 2,
        form::DATA | form::KEEP | form::MAX_UPLOAD | form::CLIENT => 3,
        _ => 4,
    }
}

pub fn actions() -> [(Action, Art, &'static str); 3] {
    [(Action::Start, Art::Play, t("Starten", "Start")), (Action::Stop, Art::Stop, t("Stoppen", "Stop")), (Action::Restart, Art::Refresh, t("Neu starten", "Restart"))]
}

fn warning(points: &[String]) -> Message {
    let text = format!("{}\n\n{}", points.join("\n\n"), t("Trotzdem speichern?", "Save anyway?"));
    Message::ask(t("Vor dem Speichern", "Before saving"), text).icon(Art::Warning)
}

/// Zeile mit Beschriftung in fester Breite.
fn line(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(LABEL, 22.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_width(LABEL);
            ui.add(egui::Label::new(label).truncate());
        });
        add(ui);
    });
}

fn edit(ui: &mut Ui, value: &mut String, standard: &str, width: f32) {
    let r = ui.add(egui::TextEdit::singleline(value).hint_text(standard).desired_width(width));
    textmenu::attach(&r, value, true);
}

fn note(ui: &mut Ui, text: &str) {
    let weak = frameject::theme::current(ui.ctx()).text_weak;
    below(ui, text, weak);
}

fn below(ui: &mut Ui, text: &str, color: egui::Color32) {
    ui.horizontal_top(|ui| {
        ui.add_space(LABEL + ui.spacing().item_spacing.x);
        ui.add(egui::Label::new(RichText::new(text).color(color).size(11.5)).wrap());
    });
    ui.add_space(4.0);
}

fn fact(ui: &mut Ui, label: &str, value: &str, copy: Option<&str>) {
    line(ui, label, |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(c) = copy {
                copy_button(ui, c);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(value).truncate()).on_hover_text(value));
        });
    });
}

fn copy_button(ui: &mut Ui, text: &str) {
    if icon_button(ui, Art::Copy, t("Kopieren", "Copy"), !text.is_empty()).clicked() {
        ui.ctx().copy_text(text.into());
    }
}

fn sample_form() -> Form {
    Form::read("REMOTEJECT_HOSTNAME=remoteject.example.com\nREMOTEJECT_PER_IP=200\nREMOTEJECT_TRUSTED_PROXY=\n")
}

fn sample_seen() -> Seen {
    let print: Vec<String> = (0u8..32).map(|i| format!("{:02X}", i.wrapping_mul(37).wrapping_add(11))).collect();
    let log = if lang() == Lang::De {
        "---- 2027-01-04 08:00:02 Dienst startet\nremoteject-server läuft auf 0.0.0.0:8444 (HTTPS)\nDatenordner: C:\\ProgramData\\Remoteject-Server\\data\n"
    } else {
        "---- 2027-01-04 08:00:02 Service is starting\nremoteject-server is running on 0.0.0.0:8444 (HTTPS)\nData folder: C:\\ProgramData\\Remoteject-Server\\data\n"
    };
    Seen { status: Status::Running, fingerprint: Some(format!("SHA256:{}", print.join(":"))), setup_code: Some("0123456789abcdef01234567".into()), log: log.into() }
}

impl WindowApp for App {
    fn logic(&mut self, ctx: &egui::Context) {
        self.prefs.look.follow_system(ctx);
        let (done, show, quit, busy) = {
            let mut s = self.lock();
            s.log = (self.page == LOG_PAGE).then_some(self.sign_ins);
            (s.done.take(), std::mem::take(&mut s.show), s.quit && s.busy.is_none(), s.busy.is_some())
        };
        if let Some((action, result)) = done {
            // Auch ein gescheiterter Neustart hat den alten Stand beendet
            self.restart_needed = false;
            self.status = match (&result, action) {
                (Err(_), _) => String::new(),
                (Ok(()), Action::Stop) => t("Der Server ist angehalten.", "The server is stopped.").into(),
                (Ok(()), _) => t("Der Server läuft.", "The server is running.").into(),
            };
            match result {
                Err(e) => self.message = Some((Message::error(name(), e), Then::Nothing)),
                Ok(()) if self.closing => ctx.send_viewport_cmd(ViewportCommand::Close),
                Ok(()) => {}
            }
            self.closing = false;
        }
        if show {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        if quit && !self.quit {
            self.quit = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            if busy {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.closing = true;
            } else if !self.quit && self.shot.is_none() && self.dirty() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.message = Some((Message::ask(t("Beenden", "Exit"), t("Es gibt Änderungen, die noch nicht gespeichert sind. Trotzdem beenden?", "There are changes that are not saved yet. Exit anyway?")), Then::Quit));
            }
            // Hier merken: bei `on_exit` ist das Fenster schon auf dem Weg nach draußen
            if let Some((place, max)) = frameject::placement::read(self.hwnd) {
                (self.prefs.place, self.prefs.maximized) = (Some(place), max);
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.check();
        if self.message.is_none() && !self.about && ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::S)) {
            self.save(&ctx, None);
        }
        let mut bar = std::mem::take(&mut self.title_bar);
        let mut locked = self.prefs.size_locked;
        bar.set_size_locked(locked);
        let right = |ui: &mut Ui| ui.with_layout(Layout::right_to_left(Align::Center), |ui| Some(size_lock(ui, &mut locked).rect)).inner;
        bar.show(ui, true, name(), |ui| self.menus(ui), right);
        if locked != self.prefs.size_locked {
            self.prefs.size_locked = locked;
            self.keep_prefs();
        }
        self.title_bar = bar;
        self.head(ui);
        self.foot(ui);
        self.body(ui);
        self.dialogs(&ctx);
        self.title_bar.publish(&ctx);
        if let Some(s) = &mut self.shot {
            self.quit |= s.tick(&ctx);
        }
    }

    fn on_exit(&mut self) {
        frameject::crash::exiting();
        self.keep_prefs();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        App::new(0, Target::sample(), Prefs::default(), None, 0)
    }

    #[test]
    fn newest_start_comes_first() {
        assert_eq!(newest_first("---- 1\na\nb\n---- 2\nc\n"), "---- 2\nc\n---- 1\na\nb");
        assert_eq!(newest_first("1 x\n2 y\n"), "2 y\n1 x", "ohne Starts Zeile für Zeile");
    }

    /// Speichern geht nur mit einer Änderung und ohne Fehler, verwerfen stellt den alten Stand her.
    #[test]
    fn saving_needs_a_valid_change() {
        let mut app = app();
        app.check();
        assert!(app.why_not().is_some(), "nichts geändert");
        app.form.port = "9443".into();
        app.check();
        assert_eq!(app.why_not(), None);
        app.form.port = "0".into();
        app.check();
        assert!(app.why_not().is_some(), "falscher Port");
        app.answer(&egui::Context::default(), Answer::No, Then::Discard);
        assert!(app.dirty(), "Nein lässt alles stehen");
        app.answer(&egui::Context::default(), Answer::Yes, Then::Discard);
        assert!(!app.dirty());
    }

    /// Speichern schreibt in die Datei, was von Hand dazukam bleibt, und der laufende Server kennt es noch nicht.
    #[test]
    fn saving_keeps_the_rest_of_the_file() {
        let d = crate::control::tests::folder("save");
        let target = Target::folder(&d);
        let mut app = App::new(0, target.clone(), Prefs::default(), None, 0);
        *app.form.field(form::KEEP) = "7".into();
        app.save(&egui::Context::default(), None);
        let text = target.home.text().unwrap().unwrap();
        assert!(text.contains("\r\nREMOTEJECT_KEEP=7\r\n") && text.contains("#REMOTEJECT_LISTEN="), "aus der Vorlage: {text}");
        assert!(!app.dirty() && !app.restart_needed);
        std::fs::write(&target.home.conf, format!("{text}# von Hand\r\nREMOTEJECT_PER_IP=9\r\n")).unwrap();
        *app.form.field(form::KEEP) = String::new();
        app.lock().seen.status = Status::Running;
        app.save(&egui::Context::default(), None);
        let text = target.home.text().unwrap().unwrap();
        assert!(text.contains("#REMOTEJECT_KEEP=50") && text.ends_with("# von Hand\r\nREMOTEJECT_PER_IP=9\r\n"), "{text}");
        assert!(app.restart_needed && app.form.get(form::PER_IP) == "9");
        // Vor einer Änderung, die PCs aussperrt, kommt die Frage
        std::fs::create_dir_all(d.join("data")).unwrap();
        std::fs::write(d.join("data").join("team.rdpdb"), "").unwrap();
        *app.form.field(form::DATA) = "neu".into();
        app.save(&egui::Context::default(), None);
        assert!(app.message.is_some() && app.dirty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn every_setting_has_a_page() {
        for (name, page) in [(form::LISTEN, 1), (form::HOSTNAME, 2), (form::DATA, 3), (form::INIT_TOKEN, 4)] {
            assert_eq!(page_of(name), page);
        }
    }
}
