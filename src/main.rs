//! Remoteject: Verwaltung von Fernverbindungen.
//! Start: `Remoteject.exe [--screenshot <png>] [--open <datei.rdpm>] [<datei.rdpm>] [<guid;guid>] [/LockApplication ...]`
//! Nach einem Update: `--nach-update <pid>` wartet, bis der alte Prozess beendet ist
//! Release-Werkzeuge: `--update-keygen <datei>`, `--update-sign <exe> <system.msi> <schlüssel> <version> <update.json>` (`update::cli`)

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backup;
mod crash;
mod crypto;
mod db;
mod dbfile;
mod dbreg;
mod defaults;
mod dialogs;
mod edition;
mod extapps;
mod fault;
#[cfg(windows)]
mod fs_bar;
mod i18n;
mod icon_art;
mod icons;
mod infopanel;
mod jumplist;
mod mainui;
mod model;
mod oldstate;
mod otp;
mod plugins;
mod proto_other;
mod proto_rdp;
#[cfg(windows)]
mod rdp_ax;
mod rdp_personal;
#[cfg(windows)]
mod rdp_window;
mod remotehelp;
mod rustdesk;
mod saving;
mod sections;
mod server;
mod session;
mod store;
mod setup;
#[cfg(windows)]
mod shortcut;
mod sshkeys;
mod tabs;
mod target;
#[cfg(windows)]
mod term;
#[cfg(test)]
mod testutil;
mod theme;
#[cfg(windows)]
mod transfer;
mod tray;
mod ui_util;
mod update;
#[cfg(windows)]
mod vnc;
#[cfg(windows)]
mod web;
mod webbar;
mod winutil;
mod wts;

use app::App;
use frameject::{fonts, placement, theme::Choice, window};
use std::path::PathBuf;

/// Verbindungen und Aufgabe vom Aufruf oder einer zweiten Instanz, bis die Datenbank bereit ist, für
/// die sie gedacht waren.
#[derive(Default)]
struct StartJobs {
    ids: Vec<String>,
    task: Option<String>,
    /// Pfad des Eintrags dieser Datenbank in der Liste
    db: Option<String>,
}

impl StartJobs {
    /// Datenbank, zu der ein Aufruf jetzt gehört: die offene, sonst die, deren Anmeldung läuft.
    fn target(app: &App) -> Option<String> {
        let i = match &app.login {
            Some(l) if app.placeholder => l.index,
            None if app.placeholder => return None,
            _ => app.db_reg.active,
        };
        app.db_reg.list.get(i).map(|e| e.path.clone())
    }

    fn add(&mut self, app: &mut App, ids: Vec<String>, task: Option<String>) {
        if ids.is_empty() && task.is_none() {
            return;
        }
        let db = Self::target(app);
        // Ohne Datenbank: die Verbindungen gehören zur geschlossenen, nicht zu der, die als nächste
        // geöffnet wird
        if db.is_none() {
            if !ids.is_empty() {
                app.info(
                    i18n::t("Verbindung starten", "Start connection"),
                    i18n::t("Es ist keine Datenbank geöffnet. Bitte zuerst die Datenbank öffnen, zu der die Verbindung gehört, und die Verknüpfung dann noch einmal starten.", "No database is open. Please open the database the connection belongs to first, then start the shortcut again."),
                );
            }
            return;
        }
        if db != self.db {
            *self = StartJobs { db, ..Default::default() };
        }
        self.ids.extend(ids);
        if task.is_some() {
            self.task = task;
        }
    }

    /// Eine Datenbank ist bereit: was für sie gedacht war. Wurde inzwischen eine andere geöffnet,
    /// verfällt es mit Meldung.
    fn take(&mut self, app: &mut App) -> (Vec<String>, Option<String>) {
        let jobs = std::mem::take(self);
        if jobs.db.is_some() && jobs.db != Self::target(app) {
            if !jobs.ids.is_empty() {
                app.info(
                    i18n::t("Verbindung starten", "Start connection"),
                    i18n::t("Inzwischen ist eine andere Datenbank geöffnet, die Verbindung wurde nicht gestartet. Bitte zu ihrer Datenbank wechseln und die Verknüpfung dann noch einmal starten.", "Another database has been opened in the meantime, the connection was not started. Please switch to its database, then start the shortcut again."),
                );
            }
            return Default::default();
        }
        (jobs.ids, jobs.task)
    }
}

/// Das laufende Hauptprogramm.
struct Main {
    app: App,
    start: StartJobs,
    /// Hell oder dunkel laut Windows beim letzten Bild (Design "Wie Windows")
    pipe_rx: Option<std::sync::mpsc::Receiver<(Vec<String>, Option<String>)>>,
    jumplist_done: bool,
    /// Automatische Update-Prüfung nach dem Start angestoßen
    /// Berichte früherer Abstürze geholt
    crash_checked: bool,
    /// Zuletzt gesetzter Fenstertitel: jeder Fensterbefehl fordert ein neues Bild an, ein Titel
    /// in jedem Bild hieße Dauerzeichnen auf der CPU
    last_title: String,
}

impl Main {
    fn logic(&mut self, ctx: &egui::Context) {
        if self.app.screenshot.is_some() {
            ctx.request_repaint();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let app = &mut self.app;
        if std::env::var_os("REMOTEJECT_DEBUG").is_some() && app.frame_no % 30 == 0 {
            eprintln!("frame {}", app.frame_no);
        }
        // Aufträge einer zweiten Instanz (Named Pipe)
        if let Some(rx) = &self.pipe_rx {
            while let Ok((ids, task)) = rx.try_recv() {
                app.raise_main();
                self.start.add(app, ids, task);
            }
        }
        if app.look.follow_system(ui.ctx()) {
            app.pal = app.look.palette();
        }
        // Startverbindungen und Sprungliste warten, bis eine Datenbank offen und entsperrt ist und
        // ein Pflichtwechsel des Kennworts samt verlangter Faktoren erledigt
        if app.db_ready() && app.frame_no > 3 && !app.setup_pending() {
            let (ids, task) = self.start.take(app);
            for id in ids {
                app.connect_start(&id);
            }
            if let Some(task) = task {
                jumplist::run_task(app, &task);
            }
            // Testschalter für Fotos: REMOTEJECT_DIALOG öffnet einen Dialog oder Zustand, die Liste der Werte
            // und ihre Bedeutung steht in CLAUDE.md (Bauen und testen); REMOTEJECT_NODB siehe App::new,
            // REMOTEJECT_DEMO_USER siehe App::demo
            if app.screenshot.is_some() && !self.jumplist_done {
                self.jumplist_done = true;
                match std::env::var("REMOTEJECT_DIALOG").as_deref() {
                    Ok("options") => dialogs::options::open(app),
                    Ok("dbsettings") => dialogs::dbsettings::open(app),
                    Ok("about") => dialogs::about::open(app, dialogs::about::Page::About),
                    Ok("groupsettings") => dialogs::settings_groups::demo(app),
                    Ok("newdb") => dialogs::database::new_database(app),
                    Ok("check") => dialogs::dbtool::open(app),
                    Ok("toolbar") => dialogs::toolbar::open(app),
                    Ok("serveropen") => dialogs::server::open(app),
                    Ok("fingerprint") => dialogs::server::demo_fingerprint(app),
                    #[cfg(windows)]
                    Ok(w @ ("vncfingerprint" | "vncchanged" | "vncunverified" | "vnclogin" | "vncopenlogin" | "vncsshkey" | "vncsshlogin")) => dialogs::vnc::demo(app, w),
                    #[cfg(windows)]
                    Ok("vnclive") => app.demo_vnc_live(),
                    #[cfg(windows)]
                    Ok("weblive") => app.demo_web_live(),
                    Ok("vncsettings") => dialogs::conn_edit::demo_vnc(app),
                    Ok("movetoserver") => dialogs::server::open_move(app),
                    Ok("update") => dialogs::update::demo(app),
                    Ok("uptodate") => app.info("Updates", &dialogs::update::up_to_date_text()),
                    Ok("changepw") => dialogs::accounts::open_change_password(app),
                    Ok("security") => dialogs::accounts::demo_security(app),
                    Ok("users") => dialogs::users::demo_users(app),
                    Ok("whosees") => dialogs::users::demo_who_sees(app),
                    Ok(w @ ("oldstate" | "oldstatelist")) => dialogs::oldstate::demo(app, w == "oldstatelist"),
                    Ok("credentials") => dialogs::credentials::demo(app),
                    Ok("credentialsscope") => dialogs::credentials::demo_scope(app),
                    Ok("access") => dialogs::access::demo(app),
                    Ok("accessnew") => dialogs::access::demo_new(app),
                    Ok("otp") => dialogs::otp_view::demo(app),
                    Ok("webcred") => dialogs::conn_edit::demo_web_cred(app),
                    Ok("webform") => dialogs::conn_edit::demo_web_form(app),
                    Ok("color") => dialogs::folder_edit::demo_color(app),
                    Ok("icons") => dialogs::folder_edit::demo_icons(app),
                    Ok("rdmimport") => crate::plugins::rdm_import::demo(app),
                    Ok("personal") => dialogs::personal::demo_tree(app),
                    Ok("personalrestore") => dialogs::personal::demo_restore(app),
                    Ok("personallost") => dialogs::personal::demo_lost(app),
                    Ok("personalcode") => dialogs::personal::demo_code(app),
                    Ok("userslogins") => dialogs::users::demo_users_logins(app),
                    Ok("usersdiscard") => dialogs::users::demo_users_discard(app),
                    Ok("rekeydb") => dialogs::rekey_db::demo(app),
                    Ok("userspause") => dialogs::users::demo_users_pause(app),
                    Ok("rekeydboffer") => dialogs::users::demo_users_offer(app),
                    Ok("escrow") => dialogs::escrow::demo(app),
                    Ok("escrowset") => dialogs::escrow::demo_set(app),
                    Ok("takeover") => dialogs::users::demo_users_takeover(app),
                    Ok("superadmin") => dialogs::superadmin::demo(app),
                    Ok("superadminusers") => dialogs::users::demo_users_superadmin(app),
                    #[cfg(windows)]
                    Ok("rdpdetached") => app.demo_rdp_detached(),
                    #[cfg(windows)]
                    Ok("snip") => dialogs::snip::demo(app),
                    #[cfg(windows)]
                    Ok("rdpresolution") => app.demo_rdp_resolution(),
                    #[cfg(windows)]
                    Ok("overview") => app.demo_overview(),
                    Ok("overviewempty") => app.demo_overview_empty(),
                    #[cfg(windows)]
                    Ok("terminal") => app.demo_terminal(),
                    Ok("transfer") => app.demo_transfer(),
                    #[cfg(windows)]
                    Ok(w @ ("transfereditor" | "transferfind")) => {
                        app.demo_transfer();
                        if let Some(x) = app.active_session().and_then(|id| app.sessions.transfer_mut(id)) {
                            x.demo_editor(w == "transferfind");
                        }
                    }
                    Ok("transfersettings") => dialogs::conn_edit::demo_transfer(app),
                    Ok(w @ ("transferlogin" | "transfertrust" | "transferchanged" | "transferexists" | "transferrights" | "transferowner")) => dialogs::transfer::open_demo(app, w),
                    Ok("termsettings") => dialogs::conn_edit::demo_term(app),
                    Ok("logbook") => {
                        let v = tabs::logbook::LogbookTab::new(app);
                        app.open_tab(Box::new(v));
                    }
                    Ok("delete") => mainui::demo_delete(app, false),
                    Ok("deleted") => mainui::demo_delete(app, true),
                    Ok("crash") => report_crashes(app, &[crash::Found { path: PathBuf::from(r"C:\Users\benutzer\AppData\Local\Remoteject\abstuerze\absturz-20261222-093000-4711.txt"), fatal: true }]),
                    Ok("serverlog") => tabs::serverlog::demo(app),
                    Ok("sshkeys") => tabs::ssh_keys::demo(app),
                    Ok("audit") => tabs::audit::demo(app),
                    Ok("remotehelp") => remotehelp::demo(app),
                    Ok("rustdesk") => rustdesk::demo(app),
                    Ok("rustdeskbooks") => rustdesk::select::demo(app),
                    Ok("rustdeskadd") => rustdesk::add::demo(app),
                    Ok("connsaving") => dialogs::conn_edit::demo_saving(app, None),
                    Ok("connwaiting") => dialogs::conn_edit::demo_saving(app, Some(app::demo_editor())),
                    Ok("savingstatus") => drop(app.demo_saving::<()>(None)),
                    Ok("savingquit") => {
                        drop(app.demo_saving::<()>(None));
                        app.quit_when_saved();
                    }
                    Ok("connedit") => dialogs::conn_edit::demo(app),
                    Ok("connnew") => dialogs::conn_edit::demo_new(app),
                    Ok("conninherit") => dialogs::conn_edit::demo_inherit(app, false),
                    Ok("folderinherit") => dialogs::conn_edit::demo_inherit(app, true),
                    Ok("foldernew") => dialogs::folder_edit::demo_new(app),
                    Ok("rdpnote") => dialogs::conn_edit::demo_personal_note(app),
                    Ok("rdpexception") => dialogs::rdp_exception::demo(app),
                    Ok("connmenu") => {
                        if let Some(id) = app.conns.iter().find(|c| !c.deleted).map(|c| c.id.clone()) {
                            app.selected = Some(app::Node::Conn(id.clone()));
                            app.shot_menu = Some(app::Node::Conn(id));
                        }
                    }
                    Ok("designmenu") => app.shot_design = true,
                    Ok("optionsmenu") => app.shot_options = true,
                    Ok("lock") => app.lock(),
                    _ => {}
                }
            }
            if !self.jumplist_done && app.screenshot.is_none() {
                self.jumplist_done = true;
                jumplist::update(app);
            }
        }
        // Nach dem Start nach Updates suchen (nicht im Bildschirmfoto-Modus)
        if app.screenshot.is_none() && app.frame_no > 3 {
            app.auto_update_check();
        }
        // Bericht über einen Absturz beim letzten Mal: mit offener Datenbank (dann auch im Logbuch) oder
        // auf dem Startbildschirm
        if app.screenshot.is_none() && !self.crash_checked && app.frame_no > 3 && (app.db_ready() || app.no_db()) {
            self.crash_checked = true;
            if let Some(dir) = crash::folder() {
                report_crashes(app, &crash::take(&dir));
            }
        }
        app.poll_pings();
        rustdesk::poll(app);
        remotehelp::poll(app);
        app.poll_login();
        app.poll_account_flush();
        app.pump_saves();
        app.poll_update(ui.ctx());
        // Overlays dieses Bilds (aufgeklappter Baum) setzen es in `mainui::ui` neu
        app.popup_open = false;
        mainui::ui(app, ui);
        let ctx = ui.ctx().clone();
        // Dialoge, darunter die Editoren des Dateitransfers
        #[cfg(windows)]
        transfer::editor::show_open(app, &ctx);
        app.run_dialogs(&ctx);
        app.title_bar.publish(&ctx);
        app.tick_sessions();
        app::periodic(app, &ctx);
        handle_close(app, &ctx);
        handle_screenshot(app, &ctx);
        let title = app::window_title(app);
        if title != self.last_title {
            self.last_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
        if !app.sessions.list.is_empty() || app.ping_rx.is_some() || app.tab_swap {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        // Gezeichnet wird nur bei Bedarf: was in diesem Bild noch angestoßen wurde (Dialoge aus
        // Sitzungsereignissen, Rückrufe), braucht ein weiteres Bild, sonst erscheint es erst bei der
        // nächsten Eingabe. Ebenso die ersten Bilder, an denen Startverbindungen und Sprungliste hängen.
        if !app.new_dialogs.is_empty() || !app.after.is_empty() || app.frame_no <= 5 {
            ctx.request_repaint();
        }
    }

    fn on_exit(&mut self) {
        crash::exiting();
        tray::stop();
        self.app.shutdown();
    }
}

/// Erst die Ersteinrichtung (nur beim allerersten Start), danach das Hauptprogramm.
enum Shell {
    Setup(Box<SetupState>),
    Main(Box<Main>),
    /// Kurzzeitig beim Wechsel
    Empty,
}

struct SetupState {
    wizard: setup::Wizard,
    hwnd: isize,
    start_ids: Vec<String>,
    start_task: Option<String>,
    first: bool,
    error: Option<String>,
}

impl window::WindowApp for Shell {
    fn logic(&mut self, ctx: &egui::Context) {
        if let Shell::Main(m) = self {
            m.logic(ctx);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let next = match self {
            Shell::Main(m) => {
                m.ui(ui);
                None
            }
            Shell::Setup(s) => {
                if s.first {
                    s.first = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::EnableButtons { close: true, minimized: true, maximize: false });
                }
                if let Some(e) = s.error.take() {
                    rfd::MessageDialog::new().set_title("Remoteject").set_description(e).set_level(rfd::MessageLevel::Error).show();
                }
                match s.wizard.ui(ui) {
                    Some(choice) => match finish_setup(&ctx, s.hwnd, choice, std::mem::take(&mut s.start_ids), s.start_task.take()) {
                        Ok(m) => Some(m),
                        Err(e) => {
                            s.error = Some(e);
                            None
                        }
                    },
                    None => None,
                }
            }
            Shell::Empty => None,
        };
        if let Some(m) = next {
            // Vom kleinen Assistenten zum Hauptfenster
            let mut size = egui::vec2(1549.0, 1094.0);
            if let Some(mon) = ctx.input(|i| i.viewport().monitor_size) {
                size = size.min(mon - egui::vec2(40.0, 80.0));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::EnableButtons { close: true, minimized: true, maximize: true });
            ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(640.0, 420.0)));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            if let Some(mon) = ctx.input(|i| i.viewport().monitor_size) {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(((mon - size) / 2.0).max(egui::Vec2::ZERO).to_pos2()));
            }
            *self = Shell::Main(m);
            ctx.request_repaint();
        }
    }

    fn on_exit(&mut self) {
        if let Shell::Main(m) = self {
            m.on_exit();
        }
    }
}

/// Ende des Assistenten: gewählten Ordner anlegen und festlegen, dann das Hauptfenster auf dem
/// Startbildschirm. Eine Datenbank entsteht hier nicht, auch kein Dialog dafür.
fn finish_setup(ctx: &egui::Context, hwnd: isize, choice: setup::Choice, start_ids: Vec<String>, start_task: Option<String>) -> Result<Box<Main>, String> {
    let dir = if choice.portable { winutil::portable_dir() } else { winutil::appdata_dir() };
    prepare_data_dir(&dir)?;
    winutil::set_data_dir(dir);
    // Datensicherung: wird die aktive Datenbank der Liste, `App::start` zeigt deren Anmeldung
    let restored = choice.restore.map(|zip| backup::restore_first_start(&zip));
    let mut main = new_main(ctx, hwnd, None, start_ids, start_task);
    if let Some(Err(e)) = restored {
        main.app.error(i18n::t("Datensicherung einspielen", "Restore backup"), &e);
    }
    Ok(main)
}

/// Datenordner anlegen und darin die (leere) Liste der Datenbanken, das Erkennungszeichen der
/// Installation.
fn prepare_data_dir(dir: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}\n{}\n\n{e}", i18n::t("Der Datenordner konnte nicht angelegt werden:", "The data folder could not be created:"), dir.display()))?;
    let mut reg = dbreg::Registry::load(dir);
    reg.set_aside(dir);
    reg.save(dir).map_err(|e| format!("{}\n{}\n\n{e}", i18n::t("Die Liste der Datenbanken konnte nicht angelegt werden:", "The list of databases could not be created:"), dir.join(dbreg::FILE).display()))
}

fn new_main(ctx: &egui::Context, hwnd: isize, screenshot: Option<PathBuf>, start_ids: Vec<String>, start_task: Option<String>) -> Box<Main> {
    let pipe_rx = if screenshot.is_none() { Some(jumplist::start_listener(ctx.clone())) } else { None };
    // Bildschirmfotos mit der Demo-Datenbank, außer in einem ausdrücklich gesetzten Datenordner
    // (REMOTEJECT_DATA) mit nicht leerer Liste oder mit REMOTEJECT_NODB (siehe `app::shot_registry`)
    let mut app = match screenshot {
        Some(png) if app::shot_registry().is_none() => App::demo(ctx, png),
        other => App::new(ctx, other),
    };
    if hwnd != 0 {
        app.host_hwnd = Some(hwnd);
    }
    app.title_bar = frameject::titlebar::TitleBar::new(hwnd, icon());
    app.about = frameject::about::About::new(icon());
    let mut start = StartJobs::default();
    start.add(&mut app, start_ids, start_task);
    Box::new(Main { app, start, pipe_rx, jumplist_done: false, crash_checked: false, last_title: String::new() })
}

/// Abstürze früherer Läufe: jeder ins Logbuch, der letzte mit unerwartetem Ende auch als Hinweis.
fn report_crashes(app: &mut App, found: &[crash::Found]) {
    for f in found {
        let (class, text) = if f.fatal {
            ("Error", i18n::t("Das Programm wurde unerwartet beendet", "The program ended unexpectedly"))
        } else {
            ("Warning", i18n::t("Fehler im Hintergrund", "Error in the background"))
        };
        app.log(class, &format!("{text} -> {}", f.path.display()), "Crash");
    }
    let Some(f) = found.iter().rev().find(|f| f.fatal) else { return };
    let path = f.path.clone();
    let text = i18n::tf(
        "Remoteject wurde beim letzten Mal unerwartet beendet. Was dabei passiert ist, steht in\n{}\n\nEingaben und Kennwörter stehen nicht darin. Ordner öffnen?",
        "Remoteject ended unexpectedly last time. What happened is described in\n{}\n\nIt contains no input and no passwords. Open the folder?",
        &[&path.display().to_string()],
    );
    app.ask(
        i18n::t("Absturzbericht", "Crash report"),
        &text,
        Box::new(move |app: &mut App| {
            if let Err(e) = winutil::shell_execute(&winutil::windows_file("explorer.exe").display().to_string(), &format!("/select,\"{}\"", path.display()), "", false, true) {
                app.error(i18n::t("Absturzbericht", "Crash report"), &e);
            }
        }),
    );
}

/// Rückfrage vor dem Beenden, höchstens eine (`DialogView::asks_quit`).
struct QuitDlg(app::MsgBox);

impl app::DialogView for QuitDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        self.0.show(ctx, app)
    }
    fn asks_quit(&self) -> bool {
        true
    }
    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        self.0.as_any()
    }
}

fn quit_text(open: usize) -> String {
    match open {
        0 => i18n::t("Möchten Sie die Anwendung beenden?", "Do you want to quit the application?").to_string(),
        1 => i18n::t("Es ist noch eine Verbindung offen. Möchten Sie die Anwendung beenden?", "One connection is still open. Do you want to quit?").to_string(),
        n => i18n::tf("Es sind noch {} Verbindungen offen. Möchten Sie die Anwendung beenden?", "{} connections are still open. Do you want to quit?", &[&n.to_string()]),
    }
}

fn handle_close(app: &mut App, ctx: &egui::Context) {
    if !ctx.input(|i| i.viewport().close_requested()) || app.screenshot.is_some() {
        return;
    }
    if app.quit_confirmed || !ask_close(app, ctx) {
        // Erst nach der Rückfrage zu offenen Sitzungen: was noch zum Server muss
        if !std::mem::take(&mut app.saves.saved_for_quit) {
            app.flush_account_soon();
        }
        if app.saving_busy() && !app.saves.quit_anyway {
            // Scheitert das Speichern, gilt die Rückfrage zu offenen Sitzungen beim nächsten Mal wieder
            app.quit_confirmed = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            app.quit_when_saved();
        }
    }
}

/// Rückfrage vor dem Beenden; `true`: sie steht jetzt da (oder stand schon), geschlossen wird nicht.
fn ask_close(app: &mut App, ctx: &egui::Context) -> bool {
    // Unbestätigter Wiederherstellungscode: der Code-Dialog fragt selbst (er ist modal, eine
    // Rückfrage daneben wäre nicht bedienbar). Gesperrt ist er zu; dann vermerkt `shutdown` es
    if !app.locked {
        if let Some(p) = app.pending_code.as_mut() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            p.quit_asked = true;
            return true;
        }
    }
    let open = app.sessions.active_count();
    // Getrennte Sitzungen zählen nicht als offen, ihr ungespeicherter Text schon
    #[cfg(windows)]
    let unsaved = app.sessions.list.iter().any(|s| s.transfer.as_ref().is_some_and(|x| x.unfinished().is_some()));
    #[cfg(not(windows))]
    let unsaved = false;
    if app.cfg_bool("WarningOnClose") || open > 0 || unsaved {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        #[allow(unused_mut)]
        let mut text = quit_text(open);
        #[cfg(windows)]
        for s in &app.sessions.list {
            if let Some(why) = s.transfer.as_ref().and_then(|x| x.unfinished()) {
                text = format!("{text}\n\n{}: {why}", s.spec.name);
            }
        }
        // Schon offen (noch einmal auf X geklickt): keine zweite
        if !app.dialogs.iter().chain(&app.new_dialogs).any(|d| d.asks_quit()) {
            app.open_dialog(Box::new(QuitDlg(app::MsgBox {
                title: "Remoteject".into(),
                text,
                glyph: icons::Glyph::Help,
                yes_no: true,
                on_yes: Some(Box::new(|app: &mut App| {
                    app.quit_confirmed = true;
                    app.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                })),
            })));
        }
        return true;
    }
    false
}

fn handle_screenshot(app: &mut App, ctx: &egui::Context) {
    let Some(job) = app.screenshot.as_mut() else { return };
    ctx.request_repaint();
    // Formularerkennung (REMOTEJECT_DETECT_URL) erst zu Ende laufen lassen
    #[cfg(windows)]
    if crate::web::detect_busy() {
        return;
    }
    // Laufende VNC-Sitzung oder Webseite (REMOTEJECT_DIALOG=vnclive|weblive): egui kennt nur sein eigenes
    // Bild, nicht das von WebView2. Hier also das Fenster, kurz nachdem die Verbindung steht
    #[cfg(windows)]
    if let Some(s) = app.sessions.list.iter().find(|s| s.vnc.is_some() || s.web.is_some()) {
        // Eine Webseite gilt als verbunden, sobald ihre Ansicht da ist, geladen ist sie erst danach
        // `REMOTEJECT_SHOT_WAIT`: länger offen lassen, zum Ausprobieren mit der Maus
        let wait = std::env::var("REMOTEJECT_SHOT_WAIT").ok().and_then(|w| w.parse().ok()).unwrap_or(if s.web.is_some() { 4 } else { 1 });
        if !app.quit_confirmed && s.connected_at.is_some_and(|t| t.elapsed().as_secs() >= wait) {
            if let Some((w, h, buf)) = app.host_hwnd.and_then(winutil::capture) {
                match image::save_buffer(&job.path, &buf, w, h, image::ColorType::Rgba8) {
                    Ok(()) => eprintln!("Screenshot gespeichert: {}", job.path.display()),
                    Err(e) => eprintln!("Screenshot fehlgeschlagen: {e}"),
                }
            }
            app.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Kommt keine Verbindung zustande, unten das Bild der Oberfläche samt Meldung
        if s.connected_at.is_some() || app.frame_no <= 1500 {
            return;
        }
    }
    // Bild kommt manchmal nicht an: nach 60 Frames ohne Ergebnis erneut anfordern
    if job.requested && app.frame_no >= 180 && app.frame_no % 60 == 0 {
        job.requested = false;
    }
    if !job.requested && app.frame_no >= 120 {
        job.requested = true;
        let slot = job.image.clone();
        let wake = ctx.clone();
        ctx.request_screenshot(move |img| {
            if let Ok(mut s) = slot.lock() {
                *s = Some(img);
            }
            wake.request_repaint();
        });
    }
    let shot = job.image.lock().ok().and_then(|mut s| s.take());
    if let Some(img) = shot {
        let (w, h) = (img.width(), img.height());
        let mut buf = Vec::with_capacity(w * h * 4);
        for px in img.pixels() {
            buf.extend_from_slice(&px.to_srgba_unmultiplied());
        }
        if let Some(dir) = job.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match image::save_buffer(&job.path, &buf, w as u32, h as u32, image::ColorType::Rgba8) {
            Ok(()) => eprintln!("Screenshot gespeichert: {}", job.path.display()),
            Err(e) => eprintln!("Screenshot fehlgeschlagen: {e}"),
        }
        app.quit_confirmed = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
    if app.frame_no > 2000 {
        eprintln!("Screenshot kam nicht an.");
        // `exit` lässt kein Drop mehr laufen: Demo-Dateien vorher weg
        app.remove_demo();
        std::process::exit(2);
    }
}

/// Wie das Programm nach den Startargumenten weitermacht.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Startup {
    /// An eine laufende Instanz weiterreichen, sonst Hauptinstanz werden
    Forward,
    /// Nach `--nach-update` lief die alte Instanz nach dem Zeitlimit noch: nicht an sie
    /// weiterreichen, selbst Hauptinstanz werden
    Claim,
    /// Bildschirmfoto: weder weiterreichen noch aufräumen
    Screenshot,
}

/// `waited`: Ergebnis von `wait_for_exit` bei `--nach-update` (`true` = alter Prozess beendet),
/// `None` ohne.
fn startup_action(screenshot: bool, waited: Option<bool>) -> Startup {
    match (screenshot, waited) {
        (true, _) => Startup::Screenshot,
        (false, Some(false)) => Startup::Claim,
        (false, _) => Startup::Forward,
    }
}

/// `--nach-update <pid>`: Prozess des Programms vor dem Update.
fn after_update_pid(args: &[String]) -> Option<u32> {
    args.iter().position(|a| a == "--nach-update").and_then(|i| args.get(i + 1)).and_then(|p| p.trim().parse().ok())
}

fn icon() -> egui::IconData {
    // Programmsymbol aus assets/make_icon.py, dasselbe wie in der exe (build.rs)
    let img = image::load_from_memory(include_bytes!("../assets/remoteject.png")).map(|i| i.into_rgba8());
    match img {
        Ok(img) => egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() },
        Err(_) => egui::IconData::default(),
    }
}

fn main() {
    // Von ssh als SSH_ASKPASS gestartet (SSH-Tunnel des VNC-Viewers): nur die Antwort ausgeben. Vor
    // allem anderen, der Fragetext in den Argumenten kann vom Server stammen
    #[cfg(windows)]
    if let Some(code) = vnc::askpass::helper() {
        std::process::exit(code);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Release-Werkzeuge (--update-keygen, --update-sign) vor allem anderen, auch vor der
    // Weitergabe an eine laufende Instanz
    if let Some(code) = update::cli(&args) {
        std::process::exit(code);
    }
    if let Some(dir) = crash::folder() {
        crash::install(concat!("Remoteject ", env!("CARGO_PKG_VERSION")), &dir);
    }
    if std::env::var_os("REMOTEJECT_DEBUG").is_some() {
        eprintln!("start {args:?}");
    }
    #[cfg(debug_assertions)]
    test_crash();
    if !args.iter().any(|a| a == "--screenshot") {
        winutil::renew_rdpm_association();
    }
    let mut screenshot: Option<PathBuf> = None;
    let mut start_ids: Vec<String> = Vec::new();
    let mut start_task: Option<String> = None;
    let after_update = after_update_pid(&args);
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--screenshot" {
            screenshot = args.get(i + 1).map(PathBuf::from);
            i += 2;
            continue;
        }
        if a == "--nach-update" {
            i += 2;
            continue;
        }
        if a == "--open" {
            if let Some(f) = args.get(i + 1) {
                start_ids.extend(jumplist::read_rdpm(f));
            }
            i += 2;
            continue;
        }
        if a.starts_with('/') && !a.contains('\\') {
            start_task = Some(a.trim_start_matches('/').to_string());
        } else if a.to_lowercase().ends_with(".rdpm") {
            start_ids.extend(jumplist::read_rdpm(a));
        } else {
            start_ids.extend(a.split(';').map(|s| s.trim().trim_matches(['{', '}']).to_string()).filter(|s| s.len() >= 32));
        }
        i += 1;
    }

    // Nach einem Update: erst warten, bis die alte Instanz beendet ist (höchstens 15 s). Bis dahin
    // wird nichts an sie weitergereicht, sonst landete der Neustart bei dem Prozess, der gerade geht.
    let waited = after_update.map(|pid| update::wait_for_exit(pid, std::time::Duration::from_secs(15)));
    let action = startup_action(screenshot.is_some(), waited);
    // Eine Instanz: weitere Aufrufe reichen ihre Verbindungen an die laufende weiter
    if action == Startup::Forward && jumplist::forward_to_running(&start_ids, start_task.as_deref()) {
        return;
    }
    // Die alte läuft nach dem Update noch: nicht an sie weiterreichen, sondern selbst starten und
    // den Mutex übernehmen, damit spätere Aufrufe hier landen. Kurz zwei Instanzen sind besser als
    // keine.
    if action == Startup::Claim {
        jumplist::claim_instance();
    }
    // Erst als Hauptinstanz: Reste eines früheren Updates neben der exe (.new, .old) und geladene
    // MSI entfernen. Eine weitergereichte Instanz räumt nichts weg, was die laufende noch braucht.
    if action != Startup::Screenshot {
        if let Ok(exe) = std::env::current_exe() {
            update::cleanup(&exe);
        }
        update::cleanup_downloads(&update::msi_base_dir());
        #[cfg(windows)]
        if winutil::existing_data_dir().is_some() {
            let own = transfer::drag::own_dir();
            transfer::drag::clean_old(&winutil::temp_dir(), &own.file_name().unwrap_or_default().to_string_lossy());
        }
    }

    // Allererster Start: Ersteinrichtung im kleinen Fenster
    if screenshot.is_none() && winutil::existing_data_dir().is_none() {
        let options = window::WindowOptions {
            title: i18n::t("Remoteject - Ersteinrichtung", "Remoteject - Initial setup").into(),
            size: setup::SIZE,
            min_size: setup::SIZE,
            icon: Some(icon()),
            ..Default::default()
        };
        let res = window::run(options, move |ctx, hwnd| {
            theme::install_fonts(ctx, fonts::JOST);
            Choice::default().apply(ctx);
            Box::new(Shell::Setup(Box::new(SetupState { wizard: setup::Wizard::new(), hwnd, start_ids, start_task, first: true, error: None })))
        });
        if let Err(e) = res {
            rfd::MessageDialog::new().set_title("Remoteject").set_description(e).set_level(rfd::MessageLevel::Error).show();
        }
        return;
    }

    // Reste von Schlüsseln des eingebauten Terminals nach einem Absturz: im Hintergrund, die
    // Oberfläche wartet nicht auf den Datenordner (kann auf einem Netzlaufwerk liegen)
    if screenshot.is_none() {
        let _ = std::thread::Builder::new().name("term-key-sweep".into()).spawn(term::key::sweep_once);
    }

    // Fenster wie zuletzt: Größe und Zustand der zuletzt aktiven Datenbank stehen in databases.json
    // (`Registry::ui`); die Datenbank selbst öffnet erst `App::new` im Fenster
    let saved_ui = if screenshot.is_some() { app::shot_settings().into_iter().collect() } else { dbreg::Registry::load(&winutil::data_dir()).ui };
    let setting = |k: &str| saved_ui.get(k).cloned();
    let ui_font = setting("UiFont").unwrap_or_default();
    let size = if screenshot.is_some() {
        egui::vec2(1549.0, 1094.0)
    } else {
        let s = setting("MainFormSize").unwrap_or_default();
        let mut it = s.split(':').filter_map(|v| v.trim().parse::<f32>().ok());
        match (it.next(), it.next()) {
            (Some(h), Some(w)) if w > 400.0 && h > 300.0 => egui::vec2(w, h - 30.0),
            _ => egui::vec2(1549.0, 1094.0),
        }
    };
    let shot_mode = screenshot.is_some() && std::env::var_os("REMOTEJECT_NOBOTTOM").is_none();
    let maximized = screenshot.is_none() && setting("MainFormState").as_deref() == Some("Maximized");
    let options = window::WindowOptions {
        title: "Remoteject".into(),
        size: [size.x, size.y],
        min_size: [640.0, 420.0],
        place: setting(app::PLACE_KEY).and_then(|s| placement::Place::parse(&s)),
        maximized,
        text_size: app::text_size(&setting("TextSize").unwrap_or_default()),
        dark: Some(app::choice(|k| setting(k).unwrap_or_default()).palette().dark),
        closing_text: i18n::t("Die Datenbank wird gesichert und geschlossen.", "The database is being backed up and closed.").into(),
        icon: if std::env::var_os("REMOTEJECT_NOICON").is_some() { None } else { Some(icon()) },
        screenshot_mode: shot_mode,
        ..Default::default()
    };
    let res = window::run(options, move |ctx, hwnd| {
        // Gleich mit der gewählten Schrift, sonst zeigte das erste Bild eine andere
        theme::install_fonts(ctx, &ui_font);
        Box::new(Shell::Main(new_main(ctx, hwnd, screenshot, start_ids, start_task)))
    });
    if let Err(e) = res {
        eprintln!("Fenster konnte nicht gestartet werden: {e}");
        rfd::MessageDialog::new().set_title("Remoteject").set_description(e).set_level(rfd::MessageLevel::Error).show();
    }
}

/// Nur im Entwicklungsbau: `REMOTEJECT_CRASH=panic|thread|fault|overflow` stürzt gleich beim Start ab.
#[cfg(debug_assertions)]
fn test_crash() {
    #[allow(unconditional_recursion)]
    fn deep(n: u64) -> u64 {
        std::hint::black_box([n; 64])[0] + deep(n + 1)
    }
    match std::env::var("REMOTEJECT_CRASH").as_deref() {
        Ok("panic") => panic!("Testabsturz"),
        Ok("thread") => drop(std::thread::spawn(|| panic!("Testabsturz")).join()),
        Ok("fault") => unsafe { std::ptr::write_volatile(std::hint::black_box(16usize) as *mut u8, 1) },
        Ok("overflow") => drop(deep(0)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frameject_is_untouched() {
        frameject::copy::check(concat!(env!("CARGO_MANIFEST_DIR"), "/vendor/frameject")).unwrap();
    }

    /// Absturz beim letzten Mal: Logbuch für jeden Bericht, eine Rückfrage nur für ein unerwartetes Ende.
    #[test]
    fn crashes_are_reported_at_start() {
        let (_g, mut app) = testutil::demo_app("crash-report", None);
        let f = |n: &str, fatal| crash::Found { path: PathBuf::from(n), fatal };
        report_crashes(&mut app, &[]);
        report_crashes(&mut app, &[f("a.txt", false)]);
        assert!(app.new_dialogs.is_empty());
        report_crashes(&mut app, &[f("b.txt", true), f("c.txt", true)]);
        assert_eq!(app.new_dialogs.len(), 1);
        let log = app.db.load_log("2000-01-01", "2100-01-01");
        for n in ["a.txt", "b.txt", "c.txt"] {
            assert!(log.iter().any(|e| e.message.ends_with(n)), "{n}");
        }
    }

    /// Eine Verknüpfung gilt nur für die Datenbank, die beim Aufruf offen war: ist inzwischen eine
    /// andere offen, verfällt sie, und ohne Datenbank wird sie gar nicht erst vorgemerkt.
    #[test]
    fn start_jobs_belong_to_their_database() {
        let _g = winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-startjobs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = testutil::open_app(&dir);
        let id = || vec!["7d1f2d3c-0000-4000-8000-000000000001".to_string()];
        let mut jobs = StartJobs::default();
        jobs.add(&mut app, id(), None);
        assert_eq!(jobs.take(&mut app).0, id(), "gleiche Datenbank");
        jobs.add(&mut app, id(), None);
        jobs.db = Some("eine-andere.rdpdb".into());
        assert!(jobs.take(&mut app).0.is_empty(), "andere Datenbank");
        app.close_db();
        jobs.add(&mut app, id(), None);
        assert!(jobs.ids.is_empty(), "keine Datenbank offen");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quit_text_counts() {
        let (none, one, two) = (quit_text(0), quit_text(1), quit_text(2));
        assert!(!none.contains('1') && !one.contains('1') && two.contains('2'), "{none} / {one} / {two}");
    }

    /// Nach dem Warten auf den alten Prozess: beendet = normal (weiterreichen, falls doch eine
    /// andere Instanz läuft); Zeitlimit = nicht an den gehenden Prozess weiterreichen, sondern selbst
    /// starten. Bildschirmfotos reichen nie weiter.
    #[test]
    fn restart_after_timeout_does_not_forward() {
        assert_eq!(startup_action(false, None), Startup::Forward);
        assert_eq!(startup_action(false, Some(true)), Startup::Forward);
        assert_eq!(startup_action(false, Some(false)), Startup::Claim);
        assert_eq!(startup_action(true, None), Startup::Screenshot);
        assert_eq!(startup_action(true, Some(false)), Startup::Screenshot);
    }

    #[test]
    fn after_update_pid_from_args() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(after_update_pid(&a(&["--nach-update", "4711"])), Some(4711));
        assert_eq!(after_update_pid(&a(&["x.rdpm", "--nach-update", "12"])), Some(12));
        assert_eq!(after_update_pid(&a(&["--nach-update"])), None);
        assert_eq!(after_update_pid(&a(&["--nach-update", "murks"])), None);
        assert_eq!(after_update_pid(&a(&["--screenshot", "a.png"])), None);
    }

    /// Die Einrichtung legt im leeren Ordner nur die leere Liste an, keine Datenbank; der Start
    /// danach endet ohne Dialog auf dem Startbildschirm.
    #[test]
    fn setup_creates_no_database() {
        let _g = winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-setup-{}", std::process::id())).join("Daten");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
        prepare_data_dir(&dir).unwrap();
        assert!(dir.join(dbreg::FILE).is_file(), "databases.json");
        assert!(dbreg::Registry::load(&dir).list.is_empty());
        std::env::set_var("REMOTEJECT_DATA", &dir);
        std::env::set_var("REMOTEJECT_REMEMBER_DIR", dir.join(testutil::REMEMBER_DIR));
        let app = App::new(&egui::Context::default(), None);
        assert!(app.no_db() && app.login.is_none(), "Startbildschirm");
        assert!(app.new_dialogs.is_empty() && app.dialogs.is_empty(), "kein Anlegen-Dialog");
        drop(app);
        let files: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect();
        assert!(!files.iter().any(|f| f.ends_with(".rdpdb") || f.ends_with(".db3")), "{files:?}");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }
}
