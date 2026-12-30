//! Menü Sicherheit: eigenes Kennwort ändern (auch der Pflichtwechsel bei der ersten Anmeldung),
//! Anmeldung absichern (Schlüsseldatei, OTP). Die Benutzerverwaltung steht in `users.rs`. Die
//! Arbeit am eigenen Konto steckt in `App::change_own_password`, `set_own_keyfile` und
//! `set_own_otp`.

use crate::app::{App, DialogView};
use crate::dbfile::file::Required;
use crate::fault::Fault;
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use egui::{vec2, Color32, RichText};

/// Mindestlänge eines neuen Kennworts
const MIN_LEN: usize = 8;

/// Erzwungene Dialoge (Pflichtwechsel, verlangte Faktoren): das Fenster `id` ist die modale Ebene,
/// Maus, Tab und Tasten erreichen nichts dahinter.
pub(crate) fn modal_layer(ctx: &egui::Context, id: egui::Id) {
    // Modale Ebene: darunter bekommt nichts mehr den Fokus (Tab, Enter); egui wertet sie ab dem
    // nächsten Bild aus, deshalb in jedem Bild setzen
    ctx.memory_mut(|m| m.set_modal_layer(egui::LayerId::new(egui::Order::Foreground, id)));
    // Die modale Ebene sperrt nur Fokus und Tasten, Mausklicks fängt erst diese Fläche ab (wie bei
    // `egui::Modal`); abgedunkelt, damit sichtbar ist, dass dahinter alles ruht
    let screen = ctx.content_rect();
    egui::Area::new(id.with("sperre")).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
        let (r, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
        ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(110));
    });
}

/// Eigenes Kennwort ändern: aktuelles (beim Pflichtwechsel das Startkennwort), neues, wiederholt.
/// Die Schlüsseldatei kommt aus der Datenbankliste. Erzwungen (`forced`, Konto mit
/// `must_change`): der Dialog ist die modale Ebene (Maus, Tab und Tasten erreichen nichts
/// dahinter), Esc und Schließen-Knopf gibt es nicht, statt "Abbrechen" schließt "Abmelden" die
/// Datenbank.
pub struct ChangePwDlg {
    pub forced: bool,
    pub old: String,
    pub new: String,
    pub new2: String,
    pub error: Option<String>,
    focus: bool,
}

impl ChangePwDlg {
    pub fn new(forced: bool) -> Self {
        ChangePwDlg { forced, old: String::new(), new: String::new(), new2: String::new(), error: None, focus: true }
    }

    /// Eingaben prüfen und das Kennwort ändern. `true`: der Dialog bleibt offen (mit Meldung).
    pub fn submit(&mut self, app: &mut App) -> bool {
        let err = if self.new.chars().count() < MIN_LEN {
            t("Das neue Kennwort muss mindestens 8 Zeichen haben.", "The new password must have at least 8 characters.").to_string()
        } else if self.new != self.new2 {
            t("Die neuen Kennwörter stimmen nicht überein.", "The new passwords do not match.").to_string()
        } else if self.new == self.old {
            t("Das neue Kennwort muss sich vom bisherigen unterscheiden.", "The new password must differ from the current one.").to_string()
        } else {
            match app.change_own_password(&self.old, &self.new) {
                Ok(()) => {
                    self.old.clear();
                    self.new2.clear();
                    // Verlangte Faktoren gleich danach, mit dem neuen Kennwort vorbelegt
                    let new = std::mem::take(&mut self.new);
                    app.enforce_factors(Some(&new));
                    return false;
                }
                Err(e) => e,
            }
        };
        self.error = Some(err);
        true
    }

    /// "Abbrechen", beim Pflichtwechsel "Abmelden": schließt dann die Datenbank. Gibt wie `show`
    /// zurück, ob der Dialog offen bleibt (nie).
    pub fn cancel(&mut self, app: &mut App) -> bool {
        if self.forced {
            app.close_db();
        }
        false
    }
}

impl DialogView for ChangePwDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let title = if self.forced { t("Eigenes Kennwort festlegen", "Set own password") } else { t("Eigenes Kennwort ändern", "Change own password") };
        let id = egui::Id::unique("changepw");
        if self.forced {
            modal_layer(ctx, id);
        }
        let mut open = true;
        let (mut ok, mut cancel) = (false, false);
        let pal = app.pal;
        let win = egui::Window::new(title)
            .id(id)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(440.0)
            .order(if self.forced { egui::Order::Foreground } else { egui::Order::Middle });
        crate::ui_util::titled(ctx, win, Glyph::Key, title, (!self.forced).then_some(&mut open), |ui| {
            if self.forced {
                ui.label(t(
                    "Du meldest dich zum ersten Mal an oder dein Kennwort wurde zurückgesetzt. Bitte ein eigenes festlegen.",
                    "You are signing in for the first time or your password was reset. Please set your own.",
                ));
                ui.add_space(8.0);
            }
            let w = 260.0;
            let rs = egui::Grid::new("changepw-felder")
                .num_columns(2)
                .spacing(vec2(12.0, 8.0))
                .show(ui, |ui| {
                    ui.label(if self.forced { t("Startkennwort:", "Start password:") } else { t("Aktuelles Kennwort:", "Current password:") });
                    let r1 = crate::ui_util::password_edit(ui, &mut self.old, w, true, None);
                    ui.end_row();
                    ui.label(t("Neues Kennwort:", "New password:"));
                    let r2 = crate::ui_util::password_edit(ui, &mut self.new, w, true, None);
                    ui.end_row();
                    ui.label(t("Wiederholen:", "Repeat:"));
                    let r3 = crate::ui_util::password_edit(ui, &mut self.new2, w, true, None);
                    ui.end_row();
                    [r1, r2, r3]
                })
                .inner;
            if std::mem::take(&mut self.focus) {
                rs[0].request_focus();
            }
            if rs.iter().any(|r| r.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                ok = true;
            }
            ui.add_space(4.0);
            ui.label(egui::RichText::new(t("Mindestens 8 Zeichen.", "At least 8 characters.")).color(pal.text_weak));
            if let Some(e) = &self.error {
                ui.add_space(4.0);
                ui.colored_label(pal.danger, e.as_str());
            }
            ui.add_space(10.0);
            ui.separator();
            // Feste Höhe: sonst nimmt die Zeile im Fenster mit Auto-Größe die ganze freie Höhe
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if self.forced { t("Abmelden", "Sign out") } else { t("Abbrechen", "Cancel") };
                let (o, c) = crate::ui_util::main_and_cancel(ui, "OK", true, label);
                if c.clicked() {
                    cancel = true;
                }
                if o.clicked() {
                    ok = true;
                }
            });
        });
        if cancel {
            return self.cancel(app);
        }
        if ok {
            return self.submit(app);
        }
        open
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

/// Sicherheit > Eigenes Kennwort ändern.
pub fn open_change_password(app: &mut App) {
    if app.db.file().is_some() && app.login_blocked().is_none() {
        app.open_dialog(Box::new(ChangePwDlg::new(false)));
    }
}

/// Sicherheit > Anmeldung absichern.
pub fn open_security(app: &mut App) {
    if app.db.file().is_some() && app.login_blocked().is_none() {
        let d = SecurityDlg::new(app, false);
        app.open_dialog(Box::new(d));
    }
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=security`): "Anmeldung absichern" mitten im Einrichten von OTP.
pub fn demo_security(app: &mut App) {
    if app.db.file().is_some() {
        let mut d = SecurityDlg::new(app, false);
        d.start_otp();
        app.open_dialog(Box::new(d));
    }
}

/// Zeichnet einen QR-Code (schwarz auf weiß mit Ruhezone).
fn qr_code(ui: &mut egui::Ui, data: &str, size: f32) {
    let Ok(code) = qrcode::QrCode::new(data.as_bytes()) else {
        ui.label(t("QR-Code konnte nicht erzeugt werden.", "Could not create the QR code."));
        return;
    };
    let n = code.width();
    let colors = code.to_colors();
    let quiet = 2usize;
    let cell = size / (n + 2 * quiet) as f32;
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 4.0, Color32::WHITE);
    for y in 0..n {
        for x in 0..n {
            if colors[y * n + x] == qrcode::Color::Dark {
                let min = rect.min + vec2((x + quiet) as f32 * cell, (y + quiet) as f32 * cell);
                painter.rect_filled(egui::Rect::from_min_size(min, vec2(cell + 0.3, cell + 0.3)), 0.0, Color32::BLACK);
            }
        }
    }
}

/// Base32-Geheimnis in Vierergruppen, zum Abtippen.
fn grouped(secret: &str) -> String {
    secret.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(" ")
}

/// Anmeldung absichern: Schlüsseldatei und OTP für das eigene Konto. Jede Aktion bestätigt das
/// aktuelle Kennwort. Erzwungen (`forced`, ein Administrator verlangt Faktoren, die fehlen): modal
/// wie der Pflichtwechsel, "Weiter" erst, wenn nichts mehr fehlt, sonst nur "Abmelden".
pub struct SecurityDlg {
    pub forced: bool,
    pub password: String,
    /// Neues OTP-Geheimnis (Base32) und `otpauth://`-Link, bis es bestätigt ist
    pub pending: Option<(String, String)>,
    pub code: String,
    pub info: Option<String>,
    pub error: Option<String>,
    /// Die Datenbank ist auf diesem PC gemerkt: die Schlüsseldatei braucht es hier nicht
    pub remembered: bool,
    username: String,
    focus: bool,
}

impl SecurityDlg {
    pub fn new(app: &App, forced: bool) -> Self {
        let username = app.db.file().map(|f| f.me().username).unwrap_or_default();
        SecurityDlg { forced, password: String::new(), pending: None, code: String::new(), info: None, error: None, remembered: app.is_remembered(), username, focus: true }
    }

    fn report(&mut self, res: Result<String, Fault>) {
        match res {
            Ok(m) => {
                self.error = None;
                self.info = Some(m);
            }
            Err(e) => {
                self.info = None;
                self.error = Some(e.text);
            }
        }
    }

    /// Schlüsseldatei `path` einrichten (auch eine andere statt der bisherigen).
    pub fn use_keyfile(&mut self, app: &mut App, path: &std::path::Path) {
        let res = app.set_own_keyfile(&self.password, Some(path)).map(|_| {
            t(
                "Schlüsseldatei eingerichtet. Ab jetzt gehört sie zu jeder Anmeldung mit Kennwort; bitte eine Sicherungskopie getrennt aufbewahren.",
                "Key file set up. From now on every sign-in with password needs it; please keep a backup copy separately.",
            )
            .to_string()
        });
        self.report(res.map_err(Fault::from));
    }

    /// "Auswählen…": vorhandene Datei wählen und einrichten.
    fn pick_keyfile(&mut self, app: &mut App) {
        if let Some(p) = rfd::FileDialog::new().set_title(t("Schlüsseldatei", "Key file")).pick_file() {
            self.use_keyfile(app, &p);
        }
    }

    /// "Neu erzeugen…": Speichern-Dialog mit Vorschlag `{konto}.key`, dann `create_keyfile`.
    fn pick_new_keyfile(&mut self, app: &mut App) {
        let Some(p) = rfd::FileDialog::new()
            .set_title(t("Neue Schlüsseldatei", "New key file"))
            .add_filter(t("Schlüsseldatei (*.key)", "Key file (*.key)"), &["key"])
            .set_file_name(format!("{}.key", crate::dbreg::safe_stem(&self.username)))
            .save_file()
        else {
            return;
        };
        self.create_keyfile(app, &p);
    }

    /// Neue Schlüsseldatei `target` anlegen und einrichten (`App::create_own_keyfile`: nie über
    /// die bisherige, erst nach geprüftem Kennwort).
    pub fn create_keyfile(&mut self, app: &mut App, target: &std::path::Path) {
        let res = app.create_own_keyfile(&self.password, target).map(|_| {
            t(
                "Neue Schlüsseldatei erzeugt und eingerichtet. Ab jetzt gehört sie zu jeder Anmeldung mit Kennwort; bitte eine Sicherungskopie getrennt aufbewahren.",
                "New key file created and set up. From now on every sign-in with password needs it; please keep a backup copy separately.",
            )
            .to_string()
        });
        self.report(res.map_err(Fault::from));
    }

    pub fn remove_keyfile(&mut self, app: &mut App) {
        let res = app.set_own_keyfile(&self.password, None).map(|_| t("Schlüsseldatei entfernt.", "Key file removed.").to_string());
        self.report(res.map_err(Fault::from));
    }

    /// "OTP einrichten": neues Geheimnis, QR-Code und Codefeld.
    pub fn start_otp(&mut self) {
        self.pending = Some(crate::otp::new_account_secret("Remoteject", &self.username));
        self.code.clear();
        self.info = None;
        self.error = None;
    }

    /// "Bestätigen": erst wenn der Code zum neuen Geheimnis passt, wird es gespeichert.
    pub fn confirm_otp(&mut self, app: &mut App) {
        let Some((secret, _)) = self.pending.clone() else { return };
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if !crate::otp::verify(&secret, &self.code, unix) {
            self.code.clear();
            return self.report(Err(t("Der Code passt nicht. Bitte den gerade angezeigten Code eingeben.", "The code does not match. Please enter the code shown right now.").into()));
        }
        let res = app.set_own_otp(&self.password, Some((&secret, &self.code))).map(|note| {
            self.pending = None;
            self.code.clear();
            let ok = t("OTP eingerichtet. Ab jetzt fragt Remoteject beim Anmelden nach dem Code.", "OTP set up. From now on Remoteject asks for the code when signing in.");
            match note {
                Some(n) => format!("{ok} {n}."),
                None => ok.to_string(),
            }
        });
        self.report(res.map_err(Fault::from));
    }

    pub fn remove_otp(&mut self, app: &mut App) {
        let res = app.set_own_otp(&self.password, None).map(|_| t("OTP entfernt.", "OTP removed.").to_string());
        self.report(res.map_err(Fault::from));
    }

    /// "Weiter" bzw. "Schließen". `true`: der Dialog bleibt offen, weil erzwungen noch etwas fehlt.
    pub fn finish(&mut self, app: &mut App) -> bool {
        if self.forced && !app.missing_factors().is_empty() {
            self.report(Err(t("Bitte zuerst einrichten, was verlangt ist.", "Please set up what is required first.").into()));
            return true;
        }
        app.resume_start();
        false
    }

    /// "Abmelden" (nur erzwungen): schließt die Datenbank.
    pub fn sign_out(&mut self, app: &mut App) -> bool {
        app.close_db();
        false
    }
}

/// Eingerichtet oder nicht, als farbiger Zusatz neben "Status:".
fn state_label(ui: &mut egui::Ui, pal: &crate::theme::Palette, on: bool) {
    let (text, color) = if on { (t("eingerichtet", "set up"), pal.ok) } else { (t("nicht eingerichtet", "not set up"), pal.text_weak) };
    ui.label(RichText::new(text).color(color));
}

#[derive(Clone, Copy)]
enum SecAct {
    Pick,
    Create,
    RemoveKeyfile,
    StartOtp,
    ConfirmOtp,
    CancelOtp,
    RemoveOtp,
    Finish,
    SignOut,
}

impl DialogView for SecurityDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let Some(me) = app.db.file().map(|f| f.me()) else { return false };
        let title = t("Anmeldung absichern", "Secure sign-in");
        let id = egui::Id::unique("security");
        if self.forced {
            modal_layer(ctx, id);
        }
        let missing = app.missing_factors();
        let pal = app.pal;
        let keyfile_path = app.db_reg.list.get(app.db_reg.active).map(|e| e.keyfile.trim().to_string()).unwrap_or_default();
        let mut open = true;
        let mut act: Option<SecAct> = None;
        let win = egui::Window::new(title)
            .id(id)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(560.0)
            .max_width(560.0)
            .order(if self.forced { egui::Order::Foreground } else { egui::Order::Middle });
        crate::ui_util::titled(ctx, win, Glyph::Shield, title, (!self.forced).then_some(&mut open), |ui| {
            ui.label(tf("Gilt nur für dein Konto \"{}\".", "Applies only to your account \"{}\".", &[&me.username]));
            if me.required != Required::default() {
                let wanted: Vec<&str> = [(me.required.keyfile, t("Schlüsseldatei", "key file")), (me.required.otp, "OTP")].into_iter().filter(|x| x.0).map(|x| x.1).collect();
                let text = if missing.is_empty() {
                    tf("Für dein Konto verlangt: {}. Alles eingerichtet.", "Required for your account: {}. Everything is set up.", &[&wanted.join(", ")])
                } else {
                    tf(
                        "Ein Administrator verlangt für dein Konto: {}. Bitte jetzt einrichten (es fehlt: {}), vorher geht es nicht weiter.",
                        "An administrator requires for your account: {}. Please set it up now (missing: {}), you cannot continue before that.",
                        &[&wanted.join(", "), &missing.join(", ")],
                    )
                };
                ui.add_space(4.0);
                ui.label(RichText::new(text).color(if missing.is_empty() { pal.text_weak } else { pal.danger }));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(t("Aktuelles Kennwort:", "Current password:"));
                let r = crate::ui_util::password_edit(ui, &mut self.password, 260.0, true, Some(t("bestätigt jede Änderung", "confirms every change")));
                if std::mem::take(&mut self.focus) && self.password.is_empty() {
                    r.request_focus();
                }
            });
            let has_pw = !self.password.is_empty();
            ui.add_space(4.0);

            crate::ui_util::group_box(ui, t("Schlüsseldatei", "Key file"), |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(t("Status:", "Status:"));
                    state_label(ui, &pal, me.uses_keyfile);
                });
                ui.label(
                    RichText::new(t(
                        "Die Datei geht in deinen Kontoschlüssel ein. Ohne sie lässt sich dein Konto mit Kennwort nicht öffnen, auch nicht mit einer Kopie der Datenbank. Bitte eine Sicherungskopie getrennt aufbewahren.",
                        "The file becomes part of your account key. Without it your account cannot be opened with the password, not even with a copy of the database. Please keep a backup copy separately.",
                    ))
                    .color(pal.text_weak),
                );
                if self.remembered {
                    ui.label(
                        RichText::new(t(
                            "Diese Datenbank ist auf diesem PC gemerkt: hier wird die Schlüsseldatei nicht gebraucht, an anderen PCs und ohne die gemerkte Anmeldung schon.",
                            "This database is remembered on this PC: the key file is not needed here, but on other PCs and without the remembered sign-in it is.",
                        ))
                        .color(pal.text_weak),
                    );
                }
                if me.uses_keyfile && !keyfile_path.is_empty() {
                    ui.label(RichText::new(&keyfile_path).monospace().color(pal.text_weak));
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if crate::ui_util::why(ui.add_enabled(has_pw, egui::Button::new(t("Auswählen…", "Choose…"))), (!has_pw).then(need_password)).clicked() {
                        act = Some(SecAct::Pick);
                    }
                    if crate::ui_util::why(ui.add_enabled(has_pw, egui::Button::new(t("Neu erzeugen…", "Create new…"))), (!has_pw).then(need_password)).clicked() {
                        act = Some(SecAct::Create);
                    }
                    if me.uses_keyfile
                        && ui
                            .add_enabled(has_pw && !me.required.keyfile, egui::Button::new(t("Entfernen", "Remove")))
                            .on_disabled_hover_text(if me.required.keyfile { t("Für dein Konto Pflicht", "Mandatory for your account") } else { need_password() })
                            .clicked()
                    {
                        act = Some(SecAct::RemoveKeyfile);
                    }
                });
            });
            ui.add_space(4.0);

            crate::ui_util::group_box(ui, t("Einmalcode (OTP)", "One-time code (OTP)"), |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(t("Status:", "Status:"));
                    state_label(ui, &pal, me.otp);
                });
                ui.label(
                    RichText::new(t(
                        "Beim Anmelden fragt Remoteject zusätzlich einen Code aus einer Authenticator-App ab (etwa Microsoft oder Google Authenticator).",
                        "When signing in, Remoteject also asks for a code from an authenticator app (such as Microsoft or Google Authenticator).",
                    ))
                    .color(pal.text_weak),
                );
                ui.add_space(4.0);
                if let Some((secret, link)) = self.pending.clone() {
                    ui.horizontal(|ui| {
                        qr_code(ui, &link, 180.0);
                        ui.vertical(|ui| {
                            ui.label(t("1. QR-Code mit der Authenticator-App scannen.", "1. Scan the QR code with the authenticator app."));
                            ui.label(RichText::new(t("Oder den Schlüssel von Hand eintragen:", "Or enter the key by hand:")).color(pal.text_weak));
                            ui.add(egui::Label::new(RichText::new(grouped(&secret)).monospace()).wrap());
                            ui.add_space(6.0);
                            ui.label(t("2. Angezeigten Code eingeben:", "2. Enter the code shown:"));
                            ui.horizontal(|ui| {
                                let r = ui.add(egui::TextEdit::singleline(&mut self.code).desired_width(90.0).font(egui::TextStyle::Monospace));
                                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                let ready = has_pw && !self.code.trim().is_empty();
                                if crate::ui_util::why(crate::ui_util::icon_button(ui, Glyph::Save, t("Bestätigen", "Confirm"), ready), if has_pw { crate::ui_util::missing(&[(!ready, t("Code", "Code"))]) } else { Some(need_password().to_string()) }.as_deref()).clicked() || (enter && ready) {
                                    act = Some(SecAct::ConfirmOtp);
                                }
                                if crate::ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), true).clicked() {
                                    act = Some(SecAct::CancelOtp);
                                }
                            });
                        });
                    });
                } else {
                    ui.horizontal(|ui| {
                        let label = if me.otp { t("Neu einrichten (anderes Handy)", "Set up again (other phone)") } else { t("OTP einrichten", "Set up OTP") };
                        if ui.button(label).clicked() {
                            act = Some(SecAct::StartOtp);
                        }
                        if me.otp
                            && ui
                                .add_enabled(has_pw && !me.required.otp, egui::Button::new(t("Entfernen", "Remove")))
                                .on_disabled_hover_text(if me.required.otp { t("Für dein Konto Pflicht", "Mandatory for your account") } else { need_password() })
                                .clicked()
                        {
                            act = Some(SecAct::RemoveOtp);
                        }
                    });
                }
            });
            if let Some(i) = &self.info {
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(i.as_str()).color(pal.text)).wrap());
            }
            if let Some(e) = &self.error {
                ui.add_space(6.0);
                ui.colored_label(pal.danger, e.as_str());
            }
            ui.add_space(10.0);
            ui.separator();
            // Feste Höhe: sonst nimmt die Zeile im Fenster mit Auto-Größe die ganze freie Höhe
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.forced {
                    let (w, c) = crate::ui_util::main_or_why(ui, t("Weiter", "Continue"), (!missing.is_empty()).then(|| t("Erst einrichten, was oben als Pflicht steht.", "First set up what is listed as mandatory above.")), t("Abmelden", "Sign out"));
                    if c.clicked() {
                        act = Some(SecAct::SignOut);
                    }
                    if w.clicked() {
                        act = Some(SecAct::Finish);
                    }
                } else if crate::ui_util::icon_button(ui, Glyph::Exit, t("Schließen", "Close"), true).clicked() {
                    act = Some(SecAct::Finish);
                }
            });
        });
        match act {
            None => open,
            Some(SecAct::Pick) => {
                self.pick_keyfile(app);
                true
            }
            Some(SecAct::Create) => {
                self.pick_new_keyfile(app);
                true
            }
            Some(SecAct::RemoveKeyfile) => {
                self.remove_keyfile(app);
                true
            }
            Some(SecAct::StartOtp) => {
                self.start_otp();
                true
            }
            Some(SecAct::ConfirmOtp) => {
                self.confirm_otp(app);
                true
            }
            Some(SecAct::CancelOtp) => {
                self.pending = None;
                self.code.clear();
                true
            }
            Some(SecAct::RemoveOtp) => {
                self.remove_otp(app);
                true
            }
            Some(SecAct::Finish) => self.finish(app),
            Some(SecAct::SignOut) => self.sign_out(app),
        }
    }

    fn enforces_factors(&self) -> bool {
        self.forced
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

// ---------------------------------------------------------------------------

/// Grund für graue Knöpfe in "Sicherheit", solange das Kennwort oben fehlt.
fn need_password() -> &'static str {
    t("Erst oben das aktuelle Kennwort eingeben.", "Enter your current password above first.")
}
