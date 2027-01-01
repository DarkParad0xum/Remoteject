//! Datenbank auf dem Remoteject-Server öffnen, eine Datenbankdatei auf den Server umziehen und
//! den Fingerabdruck eines neuen Servers bestätigen. Angemeldet wird danach wie bei Dateien
//! (`App::open_server_entry`).

use crate::app::{App, Callback, DialogView};
use crate::fault::{Fault, Kind};
use crate::i18n::{t, tf};
use crate::server::client::{HttpRemote, ServerTarget};
use egui::vec2;
use std::sync::mpsc::{Receiver, TryRecvError};

fn title() -> &'static str {
    t("Datenbank auf Server öffnen", "Open database on server")
}

/// Beispiel im Feld Server-Adresse
const ADDR_HINT: &str = "https://remoteject.firma.local";

/// Hinweis unter den Feldern: `ServerTarget::parse` hängt nie einen Port an.
fn port_hint() -> &'static str {
    t("Port nur angeben, wenn kein Reverse-Proxy davor sitzt. Standardport des Servers: 8444.", "Only give a port if no reverse proxy sits in front. Default port of the server: 8444.")
}

/// Ziel aus Adresse und Datenbankname der Eingabe.
fn target_of(addr: &str, db: &str) -> Result<ServerTarget, String> {
    let addr = addr.trim().trim_end_matches('/');
    if addr.is_empty() {
        return Err(t("Bitte die Server-Adresse eingeben.", "Please enter the server address.").into());
    }
    ServerTarget::parse(&format!("{addr}/db/{}", db.trim()))
}

/// Prüfung des Servers: `HttpRemote::probe` oder `HttpRemote::probe_db`.
type Check = fn(&ServerTarget, &str) -> Result<(), Fault>;

/// Laufende Prüfung des Servers im Hintergrund (Erreichbarkeit, Zertifikat, je nach `Check`
/// auch die Datenbank).
struct Probe {
    target: ServerTarget,
    rx: Receiver<Result<(), Fault>>,
}

impl Probe {
    fn start(app: &App, target: ServerTarget, check: Check) -> Probe {
        let pinned = app.pinned_for(&target.url());
        let (tx, rx) = std::sync::mpsc::channel();
        let (ctx, probe) = (app.ctx.clone(), target.clone());
        std::thread::spawn(move || {
            let _ = tx.send(check(&probe, &pinned));
            ctx.request_repaint();
        });
        Probe { target, rx }
    }

    /// Ergebnis, sobald es da ist.
    fn result(&self) -> Option<Result<(), Fault>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Disconnected) => Some(Err(t("Die Prüfung des Servers ist abgebrochen.", "Checking the server was aborted.").into())),
            Err(TryRecvError::Empty) => None,
        }
    }
}

/// Zeile mit Drehrad, solange die Prüfung läuft.
fn busy_row(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(t("Verbinde mit Server ...", "Connecting to server ..."));
    });
}

/// Knopfzeile OK und Abbrechen (ganz rechts), darüber, was noch fehlt; liefert (abbrechen, ok).
fn button_row(ui: &mut egui::Ui, busy: bool, open: &[(bool, &str)], enter: bool) -> (bool, bool) {
    let open = crate::ui_util::missing(open);
    crate::ui_util::missing_line(ui, open.as_deref().filter(|_| !busy));
    ui.separator();
    let reason = if busy { Some(t("Der Server wird gerade geprüft.", "The server is being checked.")) } else { open.as_deref() };
    let ready = reason.is_none();
    let (mut cancel, mut ok) = (false, false);
    // Eine Zeile hoch: sonst nimmt die Knopfzeile die ganze verfügbare Höhe und der Dialog wächst
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let (o, c) = crate::ui_util::main_or_why(ui, "OK", reason, t("Abbrechen", "Cancel"));
        if c.clicked() {
            cancel = true;
        }
        if o.clicked() || (ready && enter) {
            ok = true;
        }
    });
    (cancel, ok)
}

/// Datei > Datenbank auf Server öffnen: Adresse, Name der Datenbank am Server, Konto (vorbelegt
/// mit dem Windows-Benutzer). OK prüft den Server im Hintergrund, auch ob es die Datenbank dort
/// gibt; ist sein Zertifikat unbekannt, folgt `FingerprintDlg` und danach dieser Dialog noch
/// einmal mit derselben Prüfung. Danach steht die Datenbank in der Liste, weiter wie bei Dateien.
pub struct ServerOpenDlg {
    addr: String,
    db: String,
    user: String,
    error: Option<String>,
    probing: Option<Probe>,
    focus: bool,
}

impl ServerOpenDlg {
    pub fn new() -> Self {
        // Windows-Benutzer ohne Domäne, wie beim Anlegen einer Datenbank
        let user = crate::winutil::current_user().rsplit('\\').next().unwrap_or_default().to_lowercase();
        ServerOpenDlg { addr: String::new(), db: String::new(), user, error: None, probing: None, focus: true }
    }

    /// Mit Eingaben und gleich laufender Prüfung (nach dem bestätigten Fingerabdruck).
    fn checking(app: &App, target: ServerTarget, user: String) -> Self {
        let (addr, db) = (target.base.clone(), target.db.clone());
        ServerOpenDlg { addr, db, user, error: None, probing: Some(Probe::start(app, target, HttpRemote::probe_db)), focus: false }
    }

    /// Eingaben prüfen und den Server im Hintergrund fragen (Erreichbarkeit, Zertifikat, gibt es
    /// die Datenbank).
    fn submit(&mut self, app: &App) {
        let target = match target_of(&self.addr, &self.db) {
            Ok(t) => t,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        if self.user.trim().is_empty() {
            self.error = Some(t("Bitte das Konto eingeben.", "Please enter the account.").into());
            return;
        }
        self.error = None;
        self.probing = Some(Probe::start(app, target, HttpRemote::probe_db));
    }

    /// Ergebnis der Prüfung übernehmen; `true` = Dialog schließen.
    fn finish(&mut self, app: &mut App, target: ServerTarget, r: Result<(), Fault>) -> bool {
        let (url, name, user) = (target.url(), self.db.trim().to_string(), self.user.trim().to_string());
        match r {
            Ok(()) => match app.add_server_db(&url, &name, &user) {
                Ok(()) => true,
                Err(e) => {
                    self.error = Some(e);
                    false
                }
            },
            Err(e) => match &e.kind {
                Kind::UnknownCert(fp) => {
                    let host = target.host_id();
                    app.open_dialog(Box::new(FingerprintDlg::new(&host, fp, after_fingerprint(target, user))));
                    true
                }
                _ => {
                    self.error = Some(e.text);
                    false
                }
            },
        }
    }
}

/// Nach dem bestätigten Fingerabdruck: den Dialog wieder öffnen und erneut prüfen, jetzt mit dem
/// Fingerabdruck (sonst käme ein vertippter Name ungeprüft in die Liste).
fn after_fingerprint(target: ServerTarget, user: String) -> Callback {
    Box::new(move |app: &mut App| {
        let dlg = ServerOpenDlg::checking(app, target, user);
        app.open_dialog(Box::new(dlg));
    })
}

/// Hinweis unter der Adresse, wenn sie mit http:// beginnt. Erlaubt bleibt es: hinter einem
/// Reverse-Proxy auf demselben Host oder zum Testen.
fn http_warning(addr: &str) -> Option<&'static str> {
    let plain = addr.trim_start().get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"));
    plain.then(|| t("Achtung: http:// überträgt ohne Verschlüsselung. Nur zum Testen verwenden.", "Warning: http:// transfers without encryption. Use for testing only."))
}

/// Zeile unter der Adresse im Raster mit dem Hinweis aus `http_warning`, so breit wie die Felder.
fn http_warning_row(ui: &mut egui::Ui, addr: &str, color: egui::Color32) {
    if let Some(w) = http_warning(addr) {
        ui.label("");
        // Von oben nach unten, sonst zentriert die Zelle den umbrochenen Text über die Zeile hinaus
        ui.vertical(|ui| {
            ui.set_max_width(300.0);
            ui.add(egui::Label::new(egui::RichText::new(w).color(color).strong()).wrap());
        });
        ui.end_row();
    }
}

impl DialogView for ServerOpenDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        // Ergebnis der Prüfung
        if let Some(r) = self.probing.as_ref().and_then(Probe::result) {
            let target = self.probing.take().expect("Prüfung läuft").target;
            if self.finish(app, target, r) {
                return false;
            }
        }
        let busy = self.probing.is_some();
        let (mut cancel, mut ok) = (false, false);
        let mut open = true;
        crate::ui_util::titled(
            ctx,
            egui::Window::new(title()).id(egui::Id::unique("serveropendlg")).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(440.0),
            crate::icons::Glyph::Server,
            title(),
            Some(&mut open),
            |ui| {
                let enter_key = ui.input(|i| i.key_pressed(egui::Key::Enter));
                let mut enter = false;
                ui.add_enabled_ui(!busy, |ui| {
                    egui::Grid::new("serveropen_grid").num_columns(2).spacing(vec2(8.0, 4.0)).show(ui, |ui| {
                        ui.label(t("Server-Adresse", "Server address"));
                        let r = ui.add(egui::TextEdit::singleline(&mut self.addr).hint_text(ADDR_HINT).desired_width(300.0));
                        if std::mem::take(&mut self.focus) {
                            r.request_focus();
                        }
                        enter |= r.lost_focus();
                        ui.end_row();
                        http_warning_row(ui, &self.addr, app.pal.danger);
                        ui.label(t("Datenbank", "Database"));
                        enter |= ui.add(egui::TextEdit::singleline(&mut self.db).hint_text(t("Name am Server", "Name on the server")).desired_width(300.0)).lost_focus();
                        ui.end_row();
                        ui.label(t("Konto", "Account"));
                        enter |= ui.add(egui::TextEdit::singleline(&mut self.user).desired_width(300.0)).lost_focus();
                        ui.end_row();
                    });
                });
                let hint = format!("{} {}", port_hint(), t("Das Kennwort folgt bei der Anmeldung.", "The password follows when signing in."));
                ui.add(egui::Label::new(egui::RichText::new(hint).color(ui.visuals().weak_text_color())).wrap());
                if busy {
                    busy_row(ui);
                }
                if let Some(e) = &self.error {
                    ui.add_space(4.0);
                    ui.colored_label(app.pal.danger, e.as_str());
                }
                ui.add_space(6.0);
                let open = [(self.addr.trim().is_empty(), t("Server-Adresse", "Server address")), (self.db.trim().is_empty(), t("Datenbank", "Database")), (self.user.trim().is_empty(), t("Konto", "Account"))];
                (cancel, ok) = button_row(ui, busy, &open, enter && enter_key);
            },
        );
        if ok {
            self.submit(app);
        }
        !cancel && open
    }
}

fn move_title() -> &'static str {
    t("Auf Server umziehen", "Move to server")
}

/// Name am Server aus dem Anzeigenamen: Umlaute und ß umschrieben (ä -> ae), dann
/// `dbreg::safe_stem`, Leerzeichen als `_`, auf `[A-Za-z0-9_-]` gekürzt (wie
/// `ServerTarget::parse` ihn verlangt), höchstens 64 Zeichen.
fn server_name(display: &str) -> String {
    let plain: String = display
        .chars()
        .map(|c| match c {
            'ä' => "ae".to_string(),
            'ö' => "oe".into(),
            'ü' => "ue".into(),
            'Ä' => "Ae".into(),
            'Ö' => "Oe".into(),
            'Ü' => "Ue".into(),
            'ß' => "ss".into(),
            c => c.to_string(),
        })
        .collect();
    crate::dbreg::safe_stem(&plain).chars().map(|c| if c == ' ' { '_' } else { c }).filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(64).collect()
}

/// Datei > Auf Server umziehen: Adresse, Name am Server (vorbelegt aus dem Anzeigenamen) und
/// Einrichtungscode. OK prüft den Server im Hintergrund, ein unbekanntes Zertifikat geht über
/// `FingerprintDlg`; danach zieht `App::move_to_server` um.
pub struct MoveToServerDlg {
    addr: String,
    name: String,
    token: String,
    error: Option<String>,
    probing: Option<Probe>,
    focus: bool,
}

impl MoveToServerDlg {
    pub fn new(display: &str) -> Self {
        MoveToServerDlg { addr: String::new(), name: server_name(display), token: String::new(), error: None, probing: None, focus: true }
    }

    fn submit(&mut self, app: &App) {
        match target_of(&self.addr, &self.name) {
            Ok(target) => {
                self.error = None;
                self.probing = Some(Probe::start(app, target, HttpRemote::probe));
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Ergebnis der Prüfung übernehmen und umziehen; `true` = Dialog schließen.
    fn finish(&mut self, app: &mut App, target: ServerTarget, r: Result<(), Fault>) -> bool {
        let (addr, name, token) = (target.base.clone(), target.db.clone(), self.token.trim().to_string());
        match r {
            Ok(()) => {
                let pinned = app.pinned_for(&target.url());
                match app.move_to_server(&addr, &name, &token, &pinned) {
                    Ok(()) => true,
                    Err(e) => {
                        self.error = Some(e);
                        false
                    }
                }
            }
            Err(e) => match &e.kind {
                Kind::UnknownCert(fp) => {
                    let url = target.url();
                    let then: Callback = Box::new(move |app: &mut App| {
                        let pinned = app.pinned_for(&url);
                        if let Err(e) = app.move_to_server(&addr, &name, &token, &pinned) {
                            app.error(move_title(), &e);
                        }
                    });
                    app.open_dialog(Box::new(FingerprintDlg::new(&target.host_id(), fp, then)));
                    true
                }
                _ => {
                    self.error = Some(e.text);
                    false
                }
            },
        }
    }
}

impl DialogView for MoveToServerDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if let Some(r) = self.probing.as_ref().and_then(Probe::result) {
            let target = self.probing.take().expect("Prüfung läuft").target;
            if self.finish(app, target, r) {
                return false;
            }
        }
        let busy = self.probing.is_some();
        let (mut cancel, mut ok) = (false, false);
        let mut open = true;
        crate::ui_util::titled(
            ctx,
            egui::Window::new(move_title()).id(egui::Id::unique("movetoserverdlg")).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(440.0),
            crate::icons::Glyph::Server,
            move_title(),
            Some(&mut open),
            |ui| {
                let enter_key = ui.input(|i| i.key_pressed(egui::Key::Enter));
                let mut enter = false;
                ui.add(
                    egui::Label::new(t(
                        "Die Datenbank wird auf den Server hochgeladen und danach von dort geöffnet. Die bisherige Datei bleibt unverändert liegen.",
                        "The database is uploaded to the server and then opened from there. The previous file stays unchanged.",
                    ))
                    .wrap(),
                );
                ui.add_space(6.0);
                ui.add_enabled_ui(!busy, |ui| {
                    egui::Grid::new("movetoserver_grid").num_columns(2).spacing(vec2(8.0, 4.0)).show(ui, |ui| {
                        ui.label(t("Server-Adresse", "Server address"));
                        let r = ui.add(egui::TextEdit::singleline(&mut self.addr).hint_text(ADDR_HINT).desired_width(300.0));
                        if std::mem::take(&mut self.focus) {
                            r.request_focus();
                        }
                        enter |= r.lost_focus();
                        ui.end_row();
                        http_warning_row(ui, &self.addr, app.pal.danger);
                        ui.label(t("Name am Server", "Name on the server"));
                        enter |= ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(300.0)).lost_focus();
                        ui.end_row();
                        ui.label(t("Einrichtungscode", "Setup code"));
                        enter |= crate::ui_util::password_edit(ui, &mut self.token, 300.0, true, None).lost_focus();
                        ui.end_row();
                    });
                });
                let hint = format!(
                    "{} {}",
                    port_hint(),
                    t("Der Einrichtungscode steht beim ersten Start im Log des Servers.", "The setup code is in the server log at first start.")
                );
                ui.add(egui::Label::new(egui::RichText::new(hint).color(ui.visuals().weak_text_color())).wrap());
                if busy {
                    busy_row(ui);
                }
                if let Some(e) = &self.error {
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(egui::RichText::new(e.as_str()).color(app.pal.danger)).wrap());
                }
                ui.add_space(6.0);
                let open = [(self.addr.trim().is_empty(), t("Server-Adresse", "Server address")), (self.name.trim().is_empty(), t("Name am Server", "Name on the server")), (self.token.trim().is_empty(), t("Einrichtungscode", "Setup code"))];
                (cancel, ok) = button_row(ui, busy, &open, enter && enter_key);
            },
        );
        if ok {
            self.submit(app);
        }
        !cancel && open
    }
}

/// Erste Verbindung zu einem Server mit selbst signiertem Zertifikat: den Fingerabdruck mit dem
/// aus dem Server-Log vergleichen. Bestätigt gilt er für diese Sitzung (`App::confirmed_hosts`),
/// gespeichert wird er erst mit der gelungenen Anmeldung. `then` läuft nach dem Bestätigen.
pub struct FingerprintDlg {
    host: String,
    fp: String,
    then: Option<Callback>,
}

impl FingerprintDlg {
    pub fn new(host: &str, fp: &str, then: Callback) -> Self {
        FingerprintDlg { host: host.into(), fp: fp.into(), then: Some(then) }
    }
}

impl DialogView for FingerprintDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let title = t("Neuer Server", "New server");
        let mut keep = true;
        let mut open = true;
        crate::ui_util::titled(
            ctx,
            egui::Window::new(title).id(egui::Id::unique("fingerprintdlg")).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(460.0).max_width(520.0),
            crate::icons::Glyph::Shield,
            title,
            Some(&mut open),
            |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), egui::Sense::hover());
                    crate::icons::paint(ui.painter(), r, crate::icons::Glyph::Shield, app.pal.dark);
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(tf("Erste Verbindung zu {}", "First connection to {}", &[&self.host])).strong());
                        ui.add(egui::Label::new(t("Dieser Server ist neu. Fingerabdruck mit dem aus dem Server-Log vergleichen.", "This server is new. Compare the fingerprint with the one in the server log.")).wrap());
                    });
                });
                ui.add_space(6.0);
                ui.add(egui::Label::new(egui::RichText::new(self.fp.as_str()).monospace().size(11.5)).wrap());
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(t(
                            "Er steht beim Start des Servers im Log (Docker: docker logs remoteject-server, Windows-Dienst: Logdatei neben seinen Einstellungen). Nur bestätigen, wenn er übereinstimmt.",
                            "It is in the server log at startup (Docker: docker logs remoteject-server, Windows service: log file next to its settings). Only confirm if it matches.",
                        ))
                        .color(ui.visuals().weak_text_color()),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);
                ui.separator();
                // Eine Zeile hoch: sonst nimmt die Knopfzeile die ganze verfügbare Höhe und der Dialog wächst
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (o, c) = crate::ui_util::main_and_cancel(ui, t("Fingerabdruck stimmt", "Fingerprint matches"), true, t("Abbrechen", "Cancel"));
                    if c.clicked() {
                        keep = false;
                    }
                    if o.clicked() {
                        app.confirmed_hosts.insert(self.host.clone(), self.fp.clone());
                        if let Some(then) = self.then.take() {
                            app.after.push(then);
                        }
                        keep = false;
                    }
                });
            },
        );
        keep && open
    }
}

/// Datei > Datenbank auf Server öffnen
pub fn open(app: &mut App) {
    app.open_dialog(Box::new(ServerOpenDlg::new()));
}

/// Datei > Auf Server umziehen (auch `REMOTEJECT_DIALOG=movetoserver`)
pub fn open_move(app: &mut App) {
    let display = app.db_name();
    app.open_dialog(Box::new(MoveToServerDlg::new(&display)));
}

/// Fingerabdruck-Dialog mit Beispielwerten, für Bildschirmfotos (`REMOTEJECT_DIALOG=fingerprint`).
pub fn demo_fingerprint(app: &mut App) {
    let fp = format!("SHA256:{}", (0..32u8).map(|i| format!("{:02X}", i.wrapping_mul(37).wrapping_add(11))).collect::<Vec<_>>().join(":"));
    app.open_dialog(Box::new(FingerprintDlg::new("https://rdpm:8444", &fp, Box::new(|_| {}))));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Name am Server: Umlaute und ß umschrieben, Leerzeichen als _, sonst nur Buchstaben,
    /// Ziffern, - und _ aus dem Anzeigenamen, höchstens 64.
    #[test]
    fn server_name_from_display_name() {
        assert_eq!(server_name("IT-Kunden_2"), "IT-Kunden_2");
        assert_eq!(server_name("Büro Köln"), "Buero_Koeln");
        assert_eq!(server_name("ÄÖÜ äöü ß"), "AeOeUe_aeoeue_ss");
        assert_eq!(server_name("Team Büro (alt).x"), "Team_Buero_altx");
        assert_eq!(server_name("..."), "Datenbank");
        assert_eq!(server_name(&"a".repeat(80)).len(), 64);
        assert!(ServerTarget::parse(&format!("srv/db/{}", server_name("Team Büro"))).is_ok());
    }

    /// http:// ist erlaubt (Reverse-Proxy auf demselben Host, Tests), bekommt aber einen Hinweis.
    #[test]
    fn http_warning_only_for_http() {
        let text = t("Achtung: http:// überträgt ohne Verschlüsselung. Nur zum Testen verwenden.", "Warning: http:// transfers without encryption. Use for testing only.");
        for addr in ["http://remoteject.firma.local", " HTTP://srv:8444", "Http://10.0.0.5/db/team"] {
            assert_eq!(http_warning(addr), Some(text), "{addr}");
        }
        for addr in ["", "https://remoteject.firma.local", "remoteject.firma.local", "http", "http:/srv", "srv/http://x", "httpx://srv"] {
            assert_eq!(http_warning(addr), None, "{addr}");
        }
    }

    /// Leerer Datenordner samt Server im selben Prozess (Datenbank `team`) und Programm ohne
    /// Datenbank. Die Sperre gilt, solange der Test die Rückgabe hält.
    fn dialog_app(name: &str, tls: bool) -> (App, crate::testutil::TestServer, std::path::PathBuf, std::sync::MutexGuard<'static, ()>) {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-dlg-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("server")).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &dir);
        std::env::set_var("REMOTEJECT_REMEMBER_DIR", dir.join(crate::testutil::REMEMBER_DIR));
        let srv = crate::testutil::TestServer::start(&dir.join("server"), tls);
        let app = App::new(&egui::Context::default(), None);
        assert!(app.no_db() && app.db_reg.list.is_empty());
        (app, srv, dir, g)
    }

    /// OK im Dialog, bis die Prüfung im Hintergrund fertig ist; `true` = Dialog schließt.
    fn submit_and_wait(dlg: &mut ServerOpenDlg, app: &mut App) -> bool {
        dlg.submit(app);
        wait(dlg, app)
    }

    /// Wartet auf die laufende Prüfung und übernimmt ihr Ergebnis; `true` = Dialog schließt.
    fn wait(dlg: &mut ServerOpenDlg, app: &mut App) -> bool {
        let t0 = std::time::Instant::now();
        loop {
            let probe = dlg.probing.as_ref().expect("Prüfung läuft");
            if let Some(r) = probe.result() {
                let target = dlg.probing.take().expect("Prüfung läuft").target;
                return dlg.finish(app, target, r);
            }
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "Prüfung hängt");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn not_there(name: &str) -> String {
        tf("Die Datenbank {} gibt es auf diesem Server nicht.", "The database {} does not exist on this server.", &[name])
    }

    /// Vertippter Name: der Dialog bleibt offen mit Meldung, in die Liste kommt nichts. Die
    /// vorhandene Datenbank geht wie bisher.
    #[test]
    fn open_unknown_db_keeps_dialog() {
        let (mut app, srv, dir, _g) = dialog_app("unbekannt", false);
        let mut dlg = ServerOpenDlg::new();
        dlg.addr = srv.target().base;
        dlg.db = "vertippt".into();
        dlg.user = crate::testutil::USER.into();
        assert!(!submit_and_wait(&mut dlg, &mut app), "Dialog bleibt offen");
        assert_eq!(dlg.error.as_deref(), Some(not_there("vertippt").as_str()));
        assert!(app.db_reg.list.is_empty());
        assert!(crate::dbreg::Registry::load(&dir).list.is_empty(), "nichts in databases.json");
        dlg.db = crate::testutil::SERVER_DB.into();
        assert!(submit_and_wait(&mut dlg, &mut app), "vorhandene Datenbank");
        assert_eq!(app.db_reg.list.len(), 1);
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Erste Verbindung (unbekanntes Zertifikat): auch nach dem bestätigten Fingerabdruck kommt
    /// ein vertippter Name nicht in die Liste.
    #[test]
    fn open_unknown_db_after_fingerprint() {
        let (mut app, srv, dir, _g) = dialog_app("unbekannt-tls", true);
        let mut dlg = ServerOpenDlg::new();
        dlg.addr = srv.target().base;
        dlg.db = "vertippt".into();
        dlg.user = crate::testutil::USER.into();
        assert!(submit_and_wait(&mut dlg, &mut app), "weiter zum Fingerabdruck");
        assert_eq!(app.new_dialogs.len(), 1, "Fingerabdruck-Dialog");
        app.new_dialogs.clear();
        let target = ServerTarget::parse(&format!("{}/db/vertippt", srv.target().base)).unwrap();
        app.confirmed_hosts.insert(srv.target().host_id(), srv.fp.clone());
        after_fingerprint(target.clone(), crate::testutil::USER.into())(&mut app);
        assert!(app.db_reg.list.is_empty());
        assert!(crate::dbreg::Registry::load(&dir).list.is_empty(), "nichts in databases.json");
        assert_eq!(app.new_dialogs.len(), 1, "Dialog wieder offen, prüft erneut");
        // Dieselbe Prüfung wie im wieder geöffneten Dialog, jetzt mit dem bestätigten Fingerabdruck
        let mut dlg = ServerOpenDlg::checking(&app, target, crate::testutil::USER.into());
        assert!(!wait(&mut dlg, &mut app), "Dialog bleibt offen");
        assert_eq!(dlg.error.as_deref(), Some(not_there("vertippt").as_str()));
        assert!(app.db_reg.list.is_empty());
        let mut dlg = ServerOpenDlg::checking(&app, srv.target(), crate::testutil::USER.into());
        assert!(wait(&mut dlg, &mut app), "vorhandene Datenbank");
        assert_eq!(app.db_reg.list.len(), 1);
        drop(app);
        drop(srv);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
