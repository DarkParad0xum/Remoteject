//! Gemeinsame Editoren für Protokoll-Einstellungen und Anmeldedaten, dazu kleine Bausteine
//! (Tab-Leiste, Farbdialog, Beschreibung mit Formatierung, Zusatzdaten, Programmlisten),
//! die Verbindungs- und Ordnerdialog teilen.

use crate::app::App;
use crate::i18n::{lang, t, tf, tk, Lang};
use crate::icons::{self, Glyph};
use crate::model::*;
use crate::ui_util::{self, caption, group_box};
use egui::{vec2, Color32, Id, Rect, RichText, Sense, Stroke, StrokeKind, TextBuffer, Ui};
use std::hash::Hash;

// ---------------------------------------------------------------------------
// Kleine Helfer

fn mem_get<T: 'static + Clone + Send + Sync + Default>(ui: &Ui, id: Id) -> T {
    ui.ctx().data(|d| d.get_temp::<T>(id)).unwrap_or_default()
}

fn mem_set<T: 'static + Clone + Send + Sync>(ui: &Ui, id: Id, v: T) {
    ui.ctx().data_mut(|d| d.insert_temp(id, v));
}

/// Pfad für `place_row`, höchstens `max` breit (gemessen mit `width`): ist er länger, fallen vorn
/// Ordner weg, der letzte bleibt immer stehen.
fn short_path(path: &[String], max: f32, width: impl Fn(&str) -> f32) -> String {
    let all = path.join(" > ");
    if width(&all) <= max {
        return all;
    }
    (1..path.len()).map(|n| format!("... > {}", path[n..].join(" > "))).find(|s| width(s) <= max).unwrap_or_else(|| path.last().cloned().unwrap_or_default())
}

/// Zeile unter dem Namen: in welchem Ordner etwas liegt oder (`is_new`) angelegt wird, mit dem
/// ganzen Pfad. Zu lang für die Zeile, steht er vollständig im Hinweis.
pub fn place_row(ui: &mut Ui, app: &App, folder_id: &str, is_new: bool) {
    if app.folder(folder_id).is_none() {
        return;
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        let lead = if is_new { t("Wird angelegt in:", "Will be created in:") } else { t("Liegt in:", "Located in:") };
        ui.label(RichText::new(lead).color(app.pal.text_weak));
        folder_path(ui, app, folder_id);
    });
}

/// Symbol und Pfad eines Ordners in der laufenden Zeile, auf den Platz gekürzt.
fn folder_path(ui: &mut Ui, app: &App, folder_id: &str) {
    let path = app.place_path(folder_id);
    let Some(folder) = app.folder(folder_id).filter(|_| !path.is_empty()) else { return };
    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
    if app.is_personal_root(folder_id) {
        icons::paint(ui.painter(), r, Glyph::User, app.dark());
    } else {
        icons::paint_icon_id(ui, r, &folder.icon, &app.icon_tex, app.dark());
    }
    let font = egui::TextStyle::Body.resolve(ui.style());
    let shown = short_path(&path, ui.available_width(), |s| ui.painter().layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x);
    let full = path.join(" > ");
    let cut = shown != full;
    let label = ui.add(egui::Label::new(shown).truncate());
    if cut {
        label.on_hover_text(full);
    }
}

/// Woher Einstellungen oder Anmeldedaten kommen, die nicht an der Verbindung selbst stehen.
pub enum Origin<'a> {
    /// Geerbt: Name der Gruppeneinstellung und der Ordner, dem sie zugeordnet ist
    Folder(&'a str, &'a Folder),
    /// An der Verbindung gewählte Gruppeneinstellung, Name samt Bereich
    Group(String),
    /// Kein Ordner darüber gibt etwas vor; was dann gilt
    Nothing(&'static str),
}

/// Zeile zur Herkunft, etwa: Geerbt: "Domänen-Admin" von [Ordner] Verbindungen > Rechenzentrum
pub fn origin_row(ui: &mut Ui, app: &App, o: &Origin) {
    let weak = app.pal.text_weak;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        ui.set_min_height(22.0);
        match o {
            Origin::Folder(name, f) => {
                ui.label(RichText::new(t("Geerbt:", "Inherited:")).color(weak));
                // Höchstens die halbe Zeile, der Ordner soll immer dastehen
                let half = ui.available_width() / 2.0;
                ui.scope(|ui| {
                    ui.set_max_width(half);
                    ui.add(egui::Label::new(format!("\"{name}\"")).truncate());
                });
                ui.label(RichText::new(t("von", "from")).color(weak));
                folder_path(ui, app, &f.id);
            }
            Origin::Group(name) => {
                ui.label(RichText::new(t("Gruppeneinstellung:", "Group setting:")).color(weak));
                ui.add(egui::Label::new(format!("\"{name}\"")).truncate());
            }
            Origin::Nothing(text) => {
                ui.add(egui::Label::new(RichText::new(*text).color(weak)).truncate());
            }
        }
    });
}

/// Ausgegraute Listenzeile für etwas Geerbtes, nicht wählbar; der Text steht auch für Screenreader da.
pub fn inherited_row(ui: &mut Ui, app: &App, cells: &[(String, f32)]) {
    ui.add_enabled_ui(false, |ui| {
        let r = ui_util::grid_row(ui, &app.pal, false, cells, &[]);
        let text = cells.iter().map(|c| c.0.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, false, &text));
    });
}

/// Eine Zeile von rechts nach links (rechte Elemente zuerst, ein Feld füllt den Rest).
pub fn row_rtl<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let h = ui.spacing().interact_size.y.max(22.0);
    ui.allocate_ui_with_layout(vec2(ui.available_width(), h), egui::Layout::right_to_left(egui::Align::Center), add).inner
}

fn full_w(ui: &Ui) -> f32 {
    (ui.available_width() - 12.0).max(60.0)
}

/// Auswahlliste über Indexwerte.
fn combo_u8(ui: &mut Ui, id: impl Hash + std::fmt::Debug, value: &mut u8, opts: &[(u8, &str)], width: f32) -> bool {
    let o: Vec<(u8, String)> = opts.iter().map(|(v, s)| (*v, s.to_string())).collect();
    ui_util::combo(ui, id, width, value, &o)
}

/// Was ein Feld mit einem Geheimnis zeigt. Benutzt wird ein verborgener Wert beim Verbinden trotzdem.
#[derive(Clone, Copy, PartialEq)]
enum Secret {
    Shown,
    /// Bearbeiter ohne das Recht aus der Richtlinie: verborgen, eine Eingabe ersetzt ihn
    Replace,
    /// Leser außerhalb des eigenen Bereichs: leer, gesperrt, ohne Auge
    Locked,
}

impl Secret {
    fn at(app: &App, folder: &str) -> Secret {
        match (app.may_reveal_in(folder), app.can_edit()) {
            (true, _) => Secret::Shown,
            (false, true) => Secret::Replace,
            (false, false) => Secret::Locked,
        }
    }
}

/// Feld für ein Geheimnis (Kennwort, OTP-Geheimnis, Gateway-Kennwort).
fn secret_field(ui: &mut Ui, reveal: Secret, value: &mut String, enabled: bool, width: f32, hint: Option<&str>) -> egui::Response {
    if reveal == Secret::Shown {
        return ui_util::password_edit(ui, value, width, enabled, hint);
    }
    let mut blank = String::new();
    if reveal == Secret::Replace && enabled && ui.is_enabled() {
        // Nur was hier selbst eingetippt wurde, ist zu sehen. Gemerkt ist davon ein Hash
        let key = ui.next_auto_id().with("typed");
        let mark = |v: &str| {
            let mut h = std::hash::DefaultHasher::new();
            v.hash(&mut h);
            std::hash::Hasher::finish(&h)
        };
        let own = value.is_empty() || ui.data(|d| d.get_temp::<u64>(key)) == Some(mark(value));
        let r = if own { ui_util::password_edit(ui, value, width, true, hint) } else { ui_util::password_edit(ui, &mut blank, width, true, Some(t("gespeichert, Eingabe ersetzt es", "stored, typing replaces it"))) };
        if !blank.is_empty() {
            *value = blank;
        }
        if r.changed() {
            ui.data_mut(|d| d.insert_temp(key, mark(value)));
        }
        return r;
    }
    ui.add_enabled(false, egui::TextEdit::singleline(&mut blank).password(true).desired_width(width))
}

/// Kennwortfeld mit "Kennwort speichern" rechts daneben.
fn password_row(ui: &mut Ui, app: &App, reveal: Secret, cred: &mut Credential) {
    caption(ui, t("Kennwort", "Password"));
    row_rtl(ui, |ui| {
        ui.checkbox(&mut cred.extra.save_password, RichText::new(t("Kennwort speichern", "Save password")).color(app.pal.label_blue));
        let w = (ui.available_width() - 4.0).max(80.0);
        secret_field(ui, reveal, &mut cred.password, true, w, None);
    });
}

/// Verzögerung in ms als Textfeld: leer = keine (0), nur Ziffern, höchstens 60000.
fn delay_field(ui: &mut Ui, ms: &mut u32, on: bool) -> egui::Response {
    let mut text = if *ms == 0 { String::new() } else { ms.to_string() };
    let r = ui.add_enabled(on, egui::TextEdit::singleline(&mut text).desired_width(80.0).hint_text(t("keine", "none")));
    if r.changed() {
        *ms = parse_delay(&text);
    }
    r
}

fn parse_delay(text: &str) -> u32 {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().map(|v| v.min(60_000) as u32).unwrap_or(0)
}

/// Adresse, die "Formularfelder erkennen" vorschlägt (die der Verbindung); `id` wie bei
/// `edit_credential`. Jedes Bild neu setzen, eine selbst eingetippte Adresse geht vor.
pub fn set_detect_url(ctx: &egui::Context, id: &str, url: &str) {
    ctx.data_mut(|d| d.insert_temp(Id::unique((id, "detect_default")), url.trim().to_string()));
}

/// "Formularfelder erkennen": Adresse und Knopf; die Seite wird unsichtbar im Hintergrund geladen
/// (`web::detect_*`), gefundene ElementIDs landen in den Feldern darunter.
#[cfg(windows)]
fn detect_row(ui: &mut Ui, cred: &mut Credential, id: &str, on: bool) {
    use crate::web::{detect_start, detect_status, DetectStatus};
    let own_key = Id::unique((id, "detect_url"));
    let msg_key = Id::unique((id, "detect_msg"));
    let default: String = ui.data(|d| d.get_temp(Id::unique((id, "detect_default")))).unwrap_or_default();
    let mut url: String = ui.data(|d| d.get_temp::<String>(own_key)).unwrap_or(default.clone());
    let status = detect_status(id);
    let running = matches!(status, Some(DetectStatus::Running));
    if let Some(DetectStatus::Done(r)) = status {
        let msg = match r {
            Ok(d) => {
                let x = &mut cred.extra;
                x.web_auth_mode = 2;
                x.web_form_element = d.form.clone();
                x.web_user_element = if d.user.is_empty() { WEB_AUTO_USER.into() } else { d.user.clone() };
                x.web_pass_element = if d.pass.is_empty() { WEB_AUTO_PASS.into() } else { d.pass.clone() };
                x.web_otp_element = if d.otp.is_empty() { WEB_AUTO_OTP.into() } else { d.otp.clone() };
                x.web_submit_element = d.submit.clone();
                // Formular auf einem anderen Host (Weiterleitung zur Anmeldeseite): dort auch einfüllen
                let moved = !d.host.is_empty() && !crate::web::fill_hosts(&d.url, "").contains(&d.host);
                if moved && !crate::web::fill_hosts("", &x.web_fill_hosts).contains(&d.host) {
                    x.web_fill_hosts = if x.web_fill_hosts.trim().is_empty() { d.host.clone() } else { format!("{}, {}", x.web_fill_hosts.trim(), d.host) };
                }
                let found: Vec<String> = [
                    (t("Formular", "Form"), &d.form),
                    (t("Benutzer", "User"), &d.user),
                    (t("Kennwort", "Password"), &d.pass),
                    ("OTP", &d.otp),
                    (t("Anmeldeknopf", "Sign-in button"), &d.submit),
                ]
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(l, v)| format!("{l} \"{v}\""))
                .collect();
                let moved = if moved { format!(" {}", crate::i18n::tf("Das Formular steht auf {}, dort wird jetzt auch eingefüllt.", "The form is on {}, filling in there too now.", &[&d.host])) } else { String::new() };
                let found = if found.is_empty() { t("Felder gefunden, aber ohne ID oder Namen: das Einfüllen sucht sie selbst.", "Fields found, but without ID or name: filling in finds them itself.").to_string() } else { format!("{} {}", t("Erkannt:", "Detected:"), found.join(", ")) };
                (false, found + &moved)
            }
            Err(e) => (true, e),
        };
        ui.data_mut(|d| d.insert_temp(msg_key, msg));
    }
    caption(ui, t("Anmeldeseite für die Erkennung", "Sign-in page for detection"));
    ui.horizontal(|ui| {
        let r = ui.add_enabled(on && !running, egui::TextEdit::singleline(&mut url).desired_width(250.0).hint_text("https://..."));
        if r.changed() {
            ui.data_mut(|d| d.insert_temp(own_key, url.clone()));
        }
        if running {
            ui.spinner();
            ui.label(t("Erkenne ...", "Detecting ..."));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        } else if ui
            .add_enabled(on && !url.trim().is_empty(), egui::Button::new(t("Formularfelder erkennen", "Detect form fields")))
            .on_hover_text(t(
                "Lädt die Seite unsichtbar im Hintergrund (privat, ohne Anmeldung) und trägt die IDs von Formular, Benutzer-, Kennwort- und OTP-Feld und Anmeldeknopf ein. Es wird nichts eingefüllt oder abgeschickt.",
                "Loads the page invisibly in the background (private, not signed in) and enters the IDs of form, user, password and OTP field and sign-in button. Nothing is filled in or submitted.",
            ))
            .clicked()
        {
            ui.data_mut(|d| d.remove::<(bool, String)>(msg_key));
            detect_start(id, &url);
        }
    });
    if let Some((err, msg)) = ui.data(|d| d.get_temp::<(bool, String)>(msg_key)) {
        let text = RichText::new(msg).small();
        ui.label(if err { text.color(ui.visuals().error_fg_color) } else { text.weak() });
    }
}

/// Wohin der Code beim Anmelden kommt (`otp::MODE_*`); ohne Geheimnis ausgegraut.
fn otp_mode_row(ui: &mut Ui, cred: &mut Credential) {
    use crate::otp::*;
    caption(ui, t("OTP-Modus", "OTP mode"));
    let opts = [
        (MODE_FIELD, t("Eigenes Feld auf der Seite", "Own field on the page").to_string()),
        (MODE_AFTER_PASSWORD, t("Nach Kennwort anhängen", "Append after password").to_string()),
        (MODE_BEFORE_PASSWORD, t("Vor Kennwort einfügen", "Insert before password").to_string()),
        (MODE_AFTER_USER, t("Nach Benutzernamen anhängen", "Append after user name").to_string()),
        (MODE_BEFORE_USER, t("Vor Benutzernamen einfügen", "Insert before user name").to_string()),
    ];
    let on = !cred.extra.otp_secret.trim().is_empty();
    ui.add_enabled_ui(on, |ui| {
        ui_util::combo(ui, ("otp_mode", cred.id.as_str()), 250.0, &mut cred.extra.otp_mode, &opts);
    })
    .response
    .on_hover_text(t(
        "Manche Anmeldungen (etwa Sophos) wollen den Code direkt hinter dem Kennwort statt in einem eigenen Feld. Das Programm hängt dann beim Anmelden den jeweils gültigen Code an.",
        "Some sign-ins (Sophos, for example) want the code right after the password instead of in a separate field. The program then appends the currently valid code when signing in.",
    ));
}

/// TOTP-Geheimnis mit Vorschau des aktuellen Codes (die bleibt auch für Leser).
fn otp_row(ui: &mut Ui, app: &App, reveal: Secret, cred: &mut Credential) {
    caption(ui, t("OTP-Geheimnis (TOTP)", "OTP secret (TOTP)"));
    let w = (ui.available_width() - 4.0).max(80.0);
    secret_field(ui, reveal, &mut cred.extra.otp_secret, true, w, Some(t("Base32 oder otpauth://-Link", "Base32 or otpauth:// link")));
    otp_mode_row(ui, cred);
    let secret = cred.extra.otp_secret.trim();
    if secret.is_empty() {
        ui.label(
            RichText::new(t(
                "Das Geheimnis steht beim Einrichten der Zwei-Faktor-Anmeldung unter dem QR-Code (\"Code manuell eingeben\").",
                "The secret is shown below the QR code when setting up two-factor sign-in (\"enter code manually\").",
            ))
            .weak()
            .small(),
        );
        return;
    }
    match crate::otp::Totp::parse(secret) {
        Ok(totp) => {
            let (code, left) = totp.now();
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{} {}", t("Aktueller Code:", "Current code:"), code)).color(app.pal.label_blue));
                ui.label(RichText::new(format!("({left} s)")).weak());
                if ui.small_button(t("Kopieren", "Copy")).clicked() {
                    ui.ctx().copy_text(code.clone());
                }
            });
            // Vorschau mitzählen lassen, solange der Dialog offen ist
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
        Err(e) => {
            ui.label(RichText::new(format!("{} {e}", t("Ungültig:", "Invalid:"))).color(ui.visuals().error_fg_color));
        }
    }
}

/// Dateiauswahl mit Filter; gibt den gewählten Pfad zurück.
fn pick_file(filters: &[(&str, &[&str])]) -> Option<String> {
    let mut d = rfd::FileDialog::new();
    for (name, ext) in filters {
        d = d.add_filter(*name, ext);
    }
    d.pick_file().map(|p| p.display().to_string())
}

fn exe_filters() -> Vec<(&'static str, &'static [&'static str])> {
    vec![(t("Anwendungen (*.exe)", "Applications (*.exe)"), &["exe"][..]), (t("Alle Dateien (*.*)", "All files (*.*)"), &["*"][..])]
}

/// Glyph in fester Größe zeichnen (vor Auswahllisten).
fn glyph(ui: &mut Ui, g: Glyph, size: f32, dark: bool) {
    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    icons::paint(ui.painter(), r, g, dark);
}

// ---------------------------------------------------------------------------
// Tab-Leiste im WinForms-Stil

/// Tab-Reiter; gibt `true` zurück, wenn ein anderer Reiter gewählt wurde.
pub fn tab_strip(ui: &mut Ui, current: &mut usize, labels: &[&str]) -> bool {
    let mut changed = false;
    let font = egui::TextStyle::Body.resolve(ui.style());
    let text_col = ui.visuals().text_color();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (i, l) in labels.iter().enumerate() {
            let w = ui.painter().layout_no_wrap(l.to_string(), font.clone(), Color32::BLACK).size().x + 14.0;
            let sel = *current == i;
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, ui.is_enabled(), sel, *l));
            let r = if sel { rect } else { Rect::from_min_max(rect.min + vec2(0.0, 2.0), rect.max) };
            crate::ui_util::tab_face(ui, r, egui::CornerRadius::ZERO, sel, resp.hovered());
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, *l, font.clone(), text_col);
            if resp.clicked() && !sel {
                *current = i;
                changed = true;
            }
        }
    });
    changed
}

/// Inhalt eines Tabs mit Rahmen.
pub fn tab_page<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let stroke_col = ui.visuals().widgets.noninteractive.bg_stroke.color;
    egui::Frame::new()
        .stroke(Stroke::new(1.0, stroke_col))
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Tab-Leiste, deren Auswahl im egui-Speicher liegt.
fn mem_tabs(ui: &mut Ui, key: Id, labels: &[&str]) -> usize {
    let mut tab: usize = mem_get(ui, key);
    if tab >= labels.len() {
        tab = 0;
    }
    if tab_strip(ui, &mut tab, labels) {
        mem_set(ui, key, tab);
    }
    tab
}

// ---------------------------------------------------------------------------
// Einstellungen je Protokoll

/// Editor für die Einstellungen eines Protokolls. `at`: Ordner bzw. Bereich der
/// Einstellungen, entscheidet über Kennwortfelder (`App::may_reveal_in`).
pub fn edit_settings(ui: &mut Ui, app: &App, data: &mut ProtoSettings, enabled: bool, id: &str, at: &str) {
    let reveal = Secret::at(app, at);
    ui.push_id(("proto_settings", id), |ui| match data {
        ProtoSettings::Rdp(s) => rdp_settings(ui, app, reveal, s, enabled, id),
        ProtoSettings::Putty(s) => putty_settings(ui, s, enabled, id),
        ProtoSettings::Vnc(s) => vnc_settings(ui, reveal, s, enabled, id),
        ProtoSettings::Web(s) => web_settings(ui, s, enabled, id),
        ProtoSettings::ExtApp(s) => extapp_settings(ui, s, enabled, id),
        ProtoSettings::Transfer(s) => transfer_settings(ui, s, enabled, id),
    });
}

// ---- Dateitransfer ---------------------------------------------------------

fn transfer_security(p: TransferProto) -> &'static str {
    match p {
        TransferProto::Sftp => "SSH",
        TransferProto::Ftpes => t("TLS auf dem normalen Port (AUTH TLS)", "TLS on the normal port (AUTH TLS)"),
        TransferProto::Ftps => t("TLS von Anfang an (FTPS)", "TLS from the start (FTPS)"),
        TransferProto::WebDavs => "HTTPS",
        TransferProto::Ftp | TransferProto::WebDav => t("Keine", "None"),
    }
}

fn transfer_settings(ui: &mut Ui, s: &mut TransferSettings, enabled: bool, id: &str) {
    ui.add_enabled_ui(enabled, |ui| {
        ui.columns(2, |c| {
            group_box(&mut c[0], t("Verbindung", "Connection"), |ui| {
                let w = full_w(ui);
                // SFTP ist immer verschlüsselt, bei FTP und WebDAV gibt es die Wahl
                let kind = s.proto.protocol();
                let opts: Vec<(TransferProto, String)> = TransferProto::ALL.iter().filter(|p| p.protocol() == kind).map(|p| (*p, transfer_security(*p).to_string())).collect();
                if opts.len() > 1 {
                    caption(ui, t("Verschlüsselung", "Encryption"));
                    let mut p = s.proto;
                    if ui_util::combo(ui, (id, "transfer_proto"), w, &mut p, &opts) {
                        s.set_proto(p);
                    }
                    ui.add_space(4.0);
                }
                ui.horizontal(|ui| {
                    ui.label(t("Port", "Port"));
                    ui.add(egui::DragValue::new(&mut s.port).range(1..=65535));
                });
                if s.proto != TransferProto::Sftp {
                    ui.checkbox(&mut s.anonymous, t("Ohne Anmeldung (anonym)", "Without sign-in (anonymous)"));
                }
                if s.proto.is_ftp() {
                    ui.checkbox(&mut s.active, t("Aktiver Modus", "Active mode")).on_hover_text(t(
                        "Der Server baut die Datenverbindung zu diesem PC auf. Nur nötig, wenn der passive Modus nicht geht.",
                        "The server opens the data connection to this PC. Only needed if passive mode does not work.",
                    ));
                    caption(ui, t("Zeichensatz der Namen", "Character set of names"));
                    combo_u8(ui, (id, "transfer_charset"), &mut s.charset, &[(0, t("Automatisch", "Automatic")), (1, "UTF-8"), (2, "Windows-1252"), (3, "ISO-8859-1"), (4, "ISO-8859-15"), (5, "IBM850")], w);
                }
                if s.proto.is_dav() {
                    caption(ui, t("Pfad auf dem Server", "Path on the server"));
                    ui.add(egui::TextEdit::singleline(&mut s.dav_root).desired_width(w).hint_text("/"))
                        .on_hover_text(t("Bei Nextcloud etwa /remote.php/dav/files/benutzer/", "With Nextcloud for example /remote.php/dav/files/user/"));
                }
                if s.proto == TransferProto::Sftp {
                    ui.checkbox(&mut s.compression, t("Kompression", "Compression")).on_hover_text(t("Lohnt sich nur über langsame Leitungen.", "Only pays off on slow lines."));
                }
            });
            group_box(&mut c[1], t("Ordner und Übertragung", "Folders and transfer"), |ui| {
                let w = full_w(ui);
                caption(ui, t("Startordner auf dem Server", "Start folder on the server"));
                ui.add(egui::TextEdit::singleline(&mut s.remote_dir).desired_width(w).hint_text(t("leer: der des Servers", "empty: the server's own")));
                caption(ui, t("Startordner auf diesem PC", "Start folder on this PC"));
                ui.add(egui::TextEdit::singleline(&mut s.local_dir).desired_width(w).hint_text(t("leer: der zuletzt benutzte", "empty: the last one used")))
                    .on_hover_text(t("Umgebungsvariablen wie %USERPROFILE% gehen.", "Environment variables such as %USERPROFILE% work."));
                ui.add_space(4.0);
                egui::Grid::new((id, "transfer_limits")).num_columns(2).spacing(vec2(8.0, 4.0)).show(ui, |ui| {
                    for (label, v) in [(t("Höchstens laden (KB/s, 0 = ohne Grenze)", "Download limit (KB/s, 0 = none)"), &mut s.limit_down), (t("Höchstens senden (KB/s, 0 = ohne Grenze)", "Upload limit (KB/s, 0 = none)"), &mut s.limit_up)] {
                        ui.label(label);
                        ui.add(egui::DragValue::new(v).range(0..=1_000_000).speed(10.0));
                        ui.end_row();
                    }
                    ui.label(t("Verbindung offen halten (Sekunden, 0 = aus)", "Keep connection open (seconds, 0 = off)"));
                    ui.add(egui::DragValue::new(&mut s.keepalive).range(0..=3600));
                    ui.end_row();
                });
            });
        });
        ui.add_space(6.0);
        let (glyph, text) = if s.proto.in_the_clear() {
            (
                Glyph::Warning,
                t(
                    "Nicht verschlüsselt: Kennwort und Dateien gehen lesbar durchs Netz. Wenn der Server es kann, SFTP oder TLS nehmen.",
                    "Not encrypted: password and files cross the network in the clear. If the server supports it, use SFTP or TLS.",
                ),
            )
        } else if s.proto == TransferProto::Sftp {
            (Glyph::Shield, t("Verschlüsselt über SSH. Der Schlüssel des Servers wird gegen known_hosts des Windows-Benutzers geprüft, wie beim Terminal.", "Encrypted via SSH. The server's key is checked against the Windows user's known_hosts, as with the terminal."))
        } else {
            (Glyph::Shield, t("Verschlüsselt mit TLS. Kennt Windows die Zertifizierungsstelle nicht, fragt Remoteject beim ersten Mal nach.", "Encrypted with TLS. If the certificate authority is unknown, Remoteject asks the first time."))
        };
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
            crate::icons::paint(ui.painter(), r, glyph, ui.visuals().dark_mode);
            ui.add(egui::Label::new(text).wrap());
        });
    });
}

// ---- RDP -------------------------------------------------------------------

fn rdp_settings(ui: &mut Ui, app: &App, reveal: Secret, s: &mut RdpSettings, enabled: bool, id: &str) {
    let key = Id::unique((id, "rdp_tab"));
    // Foto: REMOTEJECT_RDP_TAB=0..2 wählt den Unterreiter (Standard, Erweitert, Verbindung) beim ersten Bild
    if app.screenshot.is_some() && ui.ctx().data(|d| d.get_temp::<usize>(key)).is_none() {
        if let Some(tab) = std::env::var("REMOTEJECT_RDP_TAB").ok().and_then(|v| v.parse::<usize>().ok()) {
            mem_set(ui, key, tab);
        }
    }
    let tab = mem_tabs(ui, key, &[t("Standard", "General"), t("Erweitert", "Advanced"), t("Verbindung", "Connection")]);
    tab_page(ui, |ui| {
        ui.add_enabled_ui(enabled, |ui| match tab {
            0 => rdp_standard(ui, app, s, enabled, id),
            1 => rdp_advanced(ui, app, reveal, s, id),
            _ => rdp_connection(ui, app, s),
        });
    });
}

fn rdp_standard(ui: &mut Ui, app: &App, s: &mut RdpSettings, enabled: bool, id: &str) {
    let drives_key = Id::unique((id, "drives_open"));
    ui.columns(2, |cols| {
        group_box(&mut cols[0], t("Anzeige", "Display"), |ui| {
            let w = full_w(ui);
            rdp_art(ui, app, s, id, w);
            rdp_colors(ui, s, id, w);
            rdp_resolution(ui, app, s, id, w);
            ui.add_space(4.0);
            rdp_dynamic(ui, s);
            // "Verbindungsqualität automatisch bestimmen" sperrt die sechs Leistungsoptionen
            let perf = !s.auto_detect_quality;
            ui.add_enabled(perf, egui::Checkbox::new(&mut s.show_drag_contents, t("Fensterinhalt beim Ziehen anzeigen", "Show window contents while dragging")));
            ui.add_enabled(perf, egui::Checkbox::new(&mut s.bitmap_caching, t("Zwischenspeichern von Bitmaps", "Bitmap caching")));
            ui.add_enabled(perf, egui::Checkbox::new(&mut s.background, t("Hintergrundbild", "Desktop background")));
            ui.add_enabled(perf, egui::Checkbox::new(&mut s.themes, t("Designs", "Visual styles")));
            rdp_smart_sizing(ui, s);
            ui.add_enabled(perf, egui::Checkbox::new(&mut s.menu_animations, t("Menü  Fensteranimationen", "Menu and window animation")));
            ui.add_enabled(perf, egui::Checkbox::new(&mut s.font_smoothing, t("Schriftartglättung", "Font smoothing")));
            ui.checkbox(&mut s.auto_detect_quality, t("Verbindungsqualität automatisch bestimmen", "Detect connection quality automatically"));
            ui.checkbox(&mut s.disable_compression, t("Komprimierung deaktivieren", "Disable compression"));
        });
        group_box(&mut cols[1], t("Optionen", "Options"), |ui| {
            let w = full_w(ui);
            rdp_sound(ui, s, id, w);
            rdp_keys(ui, s, id, w);
            ui.add_space(2.0);
            if ui_util::icon_button_w(ui, Glyph::Drive, t("Lokale Laufwerke", "Local drives"), enabled, w).clicked() {
                mem_set(ui, drives_key, true);
            }
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                let r = ui.add_enabled(!s.start_program_enabled, egui::Checkbox::new(&mut s.console, t("Konsolenverbindung", "Console session")));
                if s.start_program_enabled {
                    r.on_disabled_hover_text(t(
                        "Einstellungskonflikt: Konsolenverbindung und Programmstart schließen sich aus",
                        "Settings conflict: console session and start program exclude each other",
                    ));
                }
                row_rtl(ui, |ui| {
                    if s.port == 0 {
                        s.port = 3389;
                    }
                    ui.add(egui::DragValue::new(&mut s.port).range(1..=65535));
                    ui.label(t("Port", "Port"));
                });
            });
            ui.checkbox(&mut s.clipboard, t("Zwischenablage", "Clipboard"));
            ui.checkbox(&mut s.smartcards, t("Smartcards", "Smart cards"));
            ui.checkbox(&mut s.printers, t("Drucker", "Printers"));
            ui.checkbox(&mut s.disable_nla, t("Authentifizierung auf Netzwerkebene nicht verwenden", "Do not use network level authentication"));
            ui.checkbox(&mut s.com_ports, t("Ports (COM, LPT) weiterleiten", "Redirect ports (COM, LPT)"));
            ui.checkbox(&mut s.pnp_devices, t("Sonstige Plug & Play Geräte weiterleiten", "Redirect other Plug and Play devices"));
        });
    });
    if mem_get::<bool>(ui, drives_key) {
        drives_window(ui, s, enabled, id, drives_key);
    }
}

/// Art der Anzeige samt Hinweis auf mstsc (Reiter Standard, auch im Block-Editor der persönlichen RDP-Anzeige).
pub(crate) fn rdp_art(ui: &mut Ui, app: &App, s: &mut RdpSettings, id: &str, w: f32) {
    caption(ui, t("Art", "Type"));
    let opts: Vec<(RdpDisplay, String)> = RdpDisplay::ALL.iter().map(|d| (*d, tk(d.key()).to_string())).collect();
    // Foto: REMOTEJECT_RDP_ART_OPEN=1 hält die Auswahl aufgeklappt
    if app.screenshot.is_some() && std::env::var("REMOTEJECT_RDP_ART_OPEN").as_deref() == Ok("1") {
        egui::Popup::open_id(ui.ctx(), ui.make_persistent_id(egui::IdSalt::new((id, "rdp_art"))).with("popup"));
    }
    ui_util::combo(ui, (id, "rdp_art"), w, &mut s.display, &opts);
    if !crate::rdp_ax::uses_activex(s) {
        mstsc_hint(ui, app);
    }
}

pub(crate) fn rdp_colors(ui: &mut Ui, s: &mut RdpSettings, id: &str, w: f32) {
    caption(ui, t("Farben", "Colors"));
    combo_u8(
        ui,
        (id, "rdp_colors"),
        &mut s.color_depth,
        &[
            (8, t("256 Farben", "256 colors")),
            (15, "High Color (15 Bit)"),
            (16, "High Color (16 Bit)"),
            (24, "True Color (24 Bit)"),
            (32, "Highest Quality (32 Bit)"),
        ],
        w,
    );
}

/// Auflösung mit Auswahlliste und Hinweisen.
pub(crate) fn rdp_resolution(ui: &mut Ui, app: &App, s: &mut RdpSettings, id: &str, w: f32) {
    // Die eingetragene Auflösung gilt nur bei "Fenster" und "Tab (Auflösung beachten)",
    // sonst Tab- bzw. Bildschirmgröße (proto_rdp::build_rdp_file, rdp_ax::configure)
    let uses_res = matches!(s.display, RdpDisplay::Window | RdpDisplay::WindowMstsc | RdpDisplay::TabKeepResolution);
    caption(ui, t("Auflösung", "Resolution"));
    let res_hint = if uses_res {
        t("Auflösung am Server. Ist das Fenster kleiner, gibt es Scrollbalken, außer \"Auflösung anpassen\" ist an.", "Resolution on the server. If the window is smaller there are scroll bars, unless \"Smart sizing\" is on.")
    } else {
        t("Gilt nur bei \"Fenster\" und \"Tab (Auflösung beachten)\". Bei \"Tab\" nimmt die Sitzung die Größe des Tabs, bei Vollbild die des Bildschirms.", "Only used with \"Window\" and \"Tab (keep resolution)\". \"Tab\" uses the size of the tab, full screen the size of the screen.")
    };
    ui.add_enabled_ui(uses_res, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.add(egui::TextEdit::singleline(&mut s.resolution).desired_width((w - 40.0).max(40.0))).on_hover_text(res_hint).on_disabled_hover_text(res_hint);
            egui::ComboBox::from_id_salt((id, "rdp_res_list")).width(12.0).selected_text("").show_ui(ui, |ui| {
                for r in crate::proto_rdp::RESOLUTIONS {
                    if ui.selectable_label(s.resolution == r, r).clicked() {
                        s.resolution = r.to_string();
                    }
                }
            });
        });
    });
    if !uses_res {
        ui.label(RichText::new(t("Wird bei dieser Art nicht verwendet", "Not used with this type")).weak().small());
    }
    if uses_res && crate::proto_rdp::parse_resolution(&s.resolution).is_none() {
        ui.label(RichText::new(t("Format: Breite x Höhe, z.B. 1280x1024", "Format: width x height, e.g. 1280x1024")).color(app.pal.danger).small());
    }
}

fn high_dpi_label() -> &'static str {
    t("Hohe DPI an den Server weitergeben", "Pass high DPI on to the server")
}

fn high_dpi_hint() -> &'static str {
    t(
        "Die Skalierung des Monitors (etwa 150 %) gilt auch in der Sitzung, Text und Symbole sind dort dann gleich groß. Nach einer Änderung einmal am Server abmelden und neu verbinden.",
        "The scaling of the monitor (such as 150 %) also applies in the session, so text and icons have the same size there. After a change sign out on the server once and reconnect.",
    )
}

/// Hohe DPI in der persönlichen Anzeige: wie die Verbindung oder fest an oder aus.
pub(crate) fn rdp_high_dpi_own(ui: &mut Ui, s: &mut RdpSettings, id: &str, w: f32) {
    caption(ui, high_dpi_label());
    let opts = [(None, t("Wie Verbindung", "As connection").to_string()), (Some(true), t("An", "On").to_string()), (Some(false), t("Aus", "Off").to_string())];
    ui.scope(|ui| ui_util::combo(ui, (id, "rdp_high_dpi"), w, &mut s.high_dpi, &opts)).response.on_hover_text(high_dpi_hint());
}

/// Haken für einen Wert, der früher für alle RDP-Verbindungen gemeinsam galt: nie gesetzt zeigt er
/// den alten gemeinsamen Wert `old`.
fn own_check(ui: &mut Ui, v: &mut Option<bool>, old: bool, label: &str) -> egui::Response {
    let mut on = v.unwrap_or(old);
    let r = ui.checkbox(&mut on, label);
    if r.changed() {
        *v = Some(on);
    }
    r
}

/// Haken "Auflösung anpassen", ausgegraut wo die dynamische Auflösung Vorrang hat.
pub(crate) fn rdp_smart_sizing(ui: &mut Ui, s: &mut RdpSettings) {
    // Wo die dynamische Auflösung wirkt, hat sie Vorrang vor dem Skalieren
    let dynamic_wins = crate::rdp_ax::dynamic_wins(s);
    let smart_hint = if dynamic_wins {
        t("Ohne Wirkung, solange \"Dynamische Auflösung\" an ist: dann passt der Server seine Auflösung an.", "No effect while \"Dynamic resolution\" is on: the server then adapts its resolution.")
    } else {
        t("Skaliert das Bild der Sitzung auf die Fenstergröße. Die Auflösung am Server bleibt gleich, die Darstellung wird gestreckt oder gestaucht.", "Scales the session image to the window size. The resolution on the server stays the same, the picture is stretched or shrunk.")
    };
    ui.add_enabled(!dynamic_wins, egui::Checkbox::new(&mut s.smart_sizing, t("Auflösung anpassen", "Smart sizing")))
        .on_hover_text(smart_hint)
        .on_disabled_hover_text(smart_hint);
}

/// Sound samt Remoteaudioaufzeichnung.
pub(crate) fn rdp_sound(ui: &mut Ui, s: &mut RdpSettings, id: &str, w: f32) {
    caption(ui, t("Sound", "Sound"));
    ui_util::combo(
        ui,
        (id, "rdp_sound"),
        w,
        &mut s.sound,
        &[
            (Where3::Local, t("Auf diesem Computer", "On this computer").to_string()),
            (Where3::Remote, t("Auf dem Remotecomputer", "On the remote computer").to_string()),
            (Where3::Third, t("Nicht wiedergeben", "Do not play").to_string()),
        ],
    );
    ui.add_enabled(s.sound != Where3::Remote, egui::Checkbox::new(&mut s.audio_capture, t("Remoteaudioaufzeichnung", "Remote audio recording")));
}

pub(crate) fn rdp_keys(ui: &mut Ui, s: &mut RdpSettings, id: &str, w: f32) {
    caption(ui, t("Tastenkürzel", "Keyboard shortcuts"));
    ui_util::combo(
        ui,
        (id, "rdp_keys"),
        w,
        &mut s.keyboard_hook,
        &[
            (Where3::Local, t("Auf diesem Computer", "On this computer").to_string()),
            (Where3::Remote, t("Auf dem Remotecomputer", "On the remote computer").to_string()),
            (Where3::Third, t("Nur im Vollbildmodus", "Only in full screen").to_string()),
        ],
    );
}

/// Haken "Dynamische Auflösung", ausgegraut wo er bei Art und Weg keine Wirkung hat.
pub(crate) fn rdp_dynamic(ui: &mut Ui, s: &mut RdpSettings) {
    let dyn_hint = t(
        "Passt die Auflösung am Server an die Tab- bzw. Fenstergröße an, sobald sich das Fenster ändert (Art Tab und Fenster). Hat Vorrang vor \"Auflösung anpassen\".",
        "Adapts the resolution on the server to the tab or window size whenever the window changes (type Tab and Window). Takes precedence over \"Smart sizing\".",
    );
    let possible = crate::rdp_ax::dynamic_possible(s);
    ui.add_enabled(possible, egui::Checkbox::new(&mut s.dynamic_resolution, t("Dynamische Auflösung", "Dynamic resolution")))
        .on_hover_text(dyn_hint)
        .on_disabled_hover_text(t(
            "Wirkt bei der gewählten Art nicht. \"Tab (Auflösung beachten)\" hält die eingetragene Auflösung fest.",
            "Has no effect with the selected type. \"Tab (keep resolution)\" keeps the resolution entered.",
        ));
    if !possible {
        ui.label(RichText::new(t("Wirkt nicht bei dieser Art", "No effect with this type")).weak().small());
    }
}

/// Fenster "Lokale Laufwerke" (Bild 50).
fn drives_window(ui: &mut Ui, s: &mut RdpSettings, enabled: bool, id: &str, key: Id) {
    let ctx = ui.ctx().clone();
    let mut open = true;
    let mut close = false;
    let mut drives = crate::winutil::local_drives();
    for d in &s.drives {
        if !drives.iter().any(|x| x.eq_ignore_ascii_case(d)) {
            drives.push(d.clone());
        }
    }
    crate::ui_util::titled(&ctx, egui::Window::new(t("Lokale Laufwerke", "Local drives"))
        .id(Id::unique((id, "drives_win")))
        .collapsible(false)
        .resizable(false)
        .default_width(240.0)
        .default_pos(ctx.content_rect().center() - vec2(120.0, 150.0))
        , Glyph::Drive, t("Lokale Laufwerke", "Local drives"), Some(&mut open), |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                group_box(ui, t("Laufwerke wählen", "Choose drives"), |ui| {
                    ui.checkbox(&mut s.all_drives, t("Alle Laufwerke", "All drives"));
                    ui.add_space(2.0);
                    egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                        for d in &drives {
                            let mut on = s.all_drives || s.drives.iter().any(|x| x.eq_ignore_ascii_case(d));
                            if ui.add_enabled(!s.all_drives, egui::Checkbox::new(&mut on, d.as_str())).changed() {
                                if on {
                                    s.drives.push(d.clone());
                                } else {
                                    s.drives.retain(|x| !x.eq_ignore_ascii_case(d));
                                }
                            }
                        }
                    });
                });
            });
            ui.add_space(4.0);
            row_rtl(ui, |ui| {
                if ui_util::icon_button(ui, Glyph::Check, "Ok", true).clicked() {
                    close = true;
                }
            });
        });
    if !open || close {
        mem_set(ui, key, false);
    }
}

/// Tastaturlayouts aus der Registry (HKLM), sonst die feste Liste.
fn keyboard_layouts() -> &'static Vec<(String, String)> {
    static CACHE: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let mut v = read_keyboard_layouts();
        if v.is_empty() {
            v = crate::proto_rdp::KEYBOARD_LAYOUTS
                .iter()
                .filter(|(k, _, _)| !k.is_empty())
                .map(|(k, de, en)| (k.to_string(), format!("{} ({})", if lang() == Lang::En { en } else { de }, k)))
                .collect();
        }
        v
    })
}

#[cfg(windows)]
fn read_keyboard_layouts() -> Vec<(String, String)> {
    use crate::winutil::wide;
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ};
    let base = "SYSTEM\\CurrentControlSet\\Control\\Keyboard Layouts";
    let mut out = Vec::new();
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, wide(base).as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return out;
        }
        let mut i = 0;
        loop {
            let mut buf = [0u16; 256];
            let mut len = 256u32;
            if RegEnumKeyExW(key, i, buf.as_mut_ptr(), &mut len, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
                break;
            }
            i += 1;
            let klid = String::from_utf16_lossy(&buf[..len as usize]);
            let mut val = vec![0u16; 512];
            let mut size = (val.len() * 2) as u32;
            let r = RegGetValueW(key, wide(&klid).as_ptr(), wide("Layout Text").as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), val.as_mut_ptr() as *mut _, &mut size);
            if r == 0 {
                let n = (size as usize / 2).saturating_sub(1).min(val.len());
                let name = String::from_utf16_lossy(&val[..n]);
                out.push((klid.clone(), format!("{name} ({klid})")));
            }
        }
        RegCloseKey(key);
    }
    out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
    out
}

#[cfg(not(windows))]
fn read_keyboard_layouts() -> Vec<(String, String)> {
    Vec::new()
}

fn rdp_advanced(ui: &mut Ui, app: &App, reveal: Secret, s: &mut RdpSettings, id: &str) {
    let dark = app.dark();
    group_box(ui, t("Gatewayserver", "Gateway server"), |ui| {
        ui.horizontal(|ui| {
            ui.radio_value(&mut s.gateway, GatewayMode::Auto, t("Einstellungen automatisch ermitteln", "Detect settings automatically"));
            ui.radio_value(&mut s.gateway, GatewayMode::None, t("Nicht verwenden", "Do not use"));
            ui.radio_value(&mut s.gateway, GatewayMode::Specified, t("Einstellungen angeben", "Use these settings"));
        });
        let gw = s.gateway != GatewayMode::None;
        caption(ui, t("Server", "Server"));
        row_rtl(ui, |ui| {
            ui.add_enabled(gw, egui::Checkbox::new(&mut s.gateway_bypass_local, t("Für lokale Verbindungen umgehen", "Bypass for local addresses")));
            let w = (ui.available_width() - 4.0).max(60.0);
            ui.add_enabled(s.gateway == GatewayMode::Specified, egui::TextEdit::singleline(&mut s.gateway_server).desired_width(w));
        });
        let creds = gw && s.gateway_own_creds;
        ui.columns(4, |c| {
            c[0].label(t("Benutzername", "User name"));
            c[0].add_enabled(creds, egui::TextEdit::singleline(&mut s.gateway_user).desired_width(f32::INFINITY));
            c[1].label(t("Kennwort", "Password"));
            secret_field(&mut c[1], reveal, &mut s.gateway_password, creds, f32::INFINITY, None);
            c[2].label(t("Domäne", "Domain"));
            c[2].add_enabled(creds, egui::TextEdit::singleline(&mut s.gateway_domain).desired_width(f32::INFINITY));
            c[3].add_space(18.0);
            c[3].add_enabled(gw, egui::Checkbox::new(&mut s.gateway_own_creds, t("Eigene Anmeldedaten", "Own credentials")));
        });
    });
    group_box(ui, t("Lastausgleich (RDS-Sammlung)", "Load balancing (RDS collection)"), |ui| {
        caption(ui, t("loadbalanceinfo, nur hinter einem Connection Broker nötig", "loadbalanceinfo, only needed behind a connection broker"));
        ui.add(egui::TextEdit::singleline(&mut s.load_balance_info).desired_width(f32::INFINITY).hint_text(t("tsv://MS Terminal Services Plugin.1.<Sammlung>", "tsv://MS Terminal Services Plugin.1.<collection>")));
    });
    group_box(ui, t("Programme", "Programs"), |ui| {
        let r = ui.add_enabled(!s.console, egui::Checkbox::new(&mut s.start_program_enabled, t("Folgendes Programm bei Verbindungsherstellung starten", "Start the following program on connection")));
        if s.console {
            r.on_disabled_hover_text(t(
                "Einstellungskonflikt: Konsolenverbindung und Programmstart schließen sich aus",
                "Settings conflict: console session and start program exclude each other",
            ));
        }
        let on = s.start_program_enabled;
        ui.horizontal(|ui| {
            let w = ((ui.available_width() - 84.0 - 4.0 * ui.spacing().item_spacing.x) / 2.0 - 4.0).max(60.0);
            ui.vertical(|ui| {
                ui.label(t("Programmpfad und Dateiname", "Program path and file name"));
                ui.add_enabled(on, egui::TextEdit::singleline(&mut s.start_program).desired_width(w));
            });
            ui.vertical(|ui| {
                ui.label(t("Im folgenden Ordner starten", "Start in the following folder"));
                ui.add_enabled(on, egui::TextEdit::singleline(&mut s.start_dir).desired_width(w));
            });
            ui.vertical(|ui| {
                ui.add_space(16.0);
                if ui_util::icon_button(ui, Glyph::Open, t("Wählen", "Choose"), on).clicked() {
                    if let Some(p) = pick_file(&exe_filters()) {
                        if s.start_dir.trim().is_empty() {
                            if let Some(d) = std::path::Path::new(&p).parent() {
                                s.start_dir = d.display().to_string();
                            }
                        }
                        s.start_program = p;
                    }
                }
            });
        });
    });
    group_box(ui, t("Serverauthentifizierung", "Server authentication"), |ui| {
        ui.horizontal(|ui| {
            glyph(ui, Glyph::Certificate, 24.0, dark);
            combo_u8(
                ui,
                (id, "rdp_srvauth"),
                &mut s.server_auth,
                &[
                    (0, t("Verbinden und keine Warnung anzeigen", "Connect and don't warn me")),
                    (1, t("Keine Verbindung herstellen", "Do not connect")),
                    (2, t("Warnung anzeigen", "Warn me")),
                ],
                240.0,
            );
        });
    });
    group_box(ui, t("Tastaturlayout", "Keyboard layout"), |ui| {
        ui.horizontal(|ui| {
            glyph(ui, Glyph::Keyboard, 24.0, dark);
            ui.vertical(|ui| {
                if s.keyboard_layout.trim() == "00000000" {
                    s.keyboard_layout.clear();
                }
                let layouts = keyboard_layouts();
                let mut opts: Vec<(String, String)> = vec![(String::new(), t("Keine Vorauswahl", "No preselection").to_string())];
                opts.extend(layouts.iter().cloned());
                if !s.keyboard_layout.is_empty() {
                    if let Some((k, _)) = opts.iter().find(|(k, _)| k.eq_ignore_ascii_case(&s.keyboard_layout)) {
                        s.keyboard_layout = k.clone();
                    } else {
                        opts.push((s.keyboard_layout.clone(), format!("({})", s.keyboard_layout)));
                    }
                }
                let w = full_w(ui);
                ui_util::combo(ui, (id, "rdp_kbd"), w, &mut s.keyboard_layout, &opts);
                ui.label(t("Diese Einstellung wird nur beim neu anmelden am Remote Host wirksam!", "This setting only takes effect on a new logon at the remote host!"));
            });
        });
    });
}

/// Unterreiter "Verbindung": Anmeldung, Verhalten beim Trennen, Umleitungen, Netzwerk, RemoteApp.
fn rdp_connection(ui: &mut Ui, app: &App, s: &mut RdpSettings) {
    ui.label(RichText::new(t(
        "Kameras, USB-Geräte und RemoteApp kann das eingebettete Steuerelement nicht, die Verbindung startet dann über mstsc (wie bei der Art \"Vollbild (Mehrere Monitore)\").",
        "Cameras, USB devices and RemoteApp are not available in the embedded control, the connection then starts through mstsc (as with the type \"Full screen (multiple monitors)\").",
    ))
    .weak());
    if !crate::rdp_ax::uses_activex(s) {
        mstsc_hint(ui, app);
    }
    ui.columns(2, |cols| {
        group_box(&mut cols[0], t("Anmeldung", "Sign-in"), |ui| {
            ui.checkbox(&mut s.entra_auth, t("Microsoft Entra ID Anmeldung", "Microsoft Entra ID sign-in"));
            if ui.add_enabled(!s.remote_guard, egui::Checkbox::new(&mut s.restricted_admin, t("Restricted Admin Modus", "Restricted Admin mode"))).changed() && s.restricted_admin {
                s.remote_guard = false;
            }
            if ui.add_enabled(!s.restricted_admin, egui::Checkbox::new(&mut s.remote_guard, t("Remote Credential Guard", "Remote Credential Guard"))).changed() && s.remote_guard {
                s.restricted_admin = false;
            }
        });
        let old: RdpConfig = app.db.get_config(Protocol::Rdp);
        group_box(&mut cols[0], t("Verbindung", "Connection"), |ui| {
            own_check(ui, &mut s.auto_reconnect, old.auto_reconnect, t("Automatisch neu verbinden", "Reconnect automatically"))
                .on_hover_text(t("Stellt die Sitzung nach einer Netzstörung von selbst wieder her.", "Restores the session by itself after a network failure."));
            own_check(ui, &mut s.high_dpi, old.high_dpi, high_dpi_label()).on_hover_text(high_dpi_hint());
            own_check(ui, &mut s.logoff_on_disconnect, old.logoff_on_disconnect, t("Beim Trennen Benutzer abmelden", "Log off user on disconnect"))
                .on_hover_text(t("Wer den Tab schließt, wird am Server abgemeldet statt nur getrennt.", "Closing the tab signs out on the server instead of just disconnecting."));
            own_check(ui, &mut s.logoff_via_keyboard, old.logoff_via_keyboard, t("Über Tastatureingabe abmelden", "Log off via keyboard input"))
                .on_hover_text(t("Meldet mit Tasten in der Sitzung ab (Windows+R) statt über die Schnittstelle des Servers. Hilft, wenn das Konto dort keine Rechte zum Abmelden hat.", "Signs out with keys in the session (Windows+R) instead of the interface of the server. Helps if the account has no permission to sign out there."));
        });
        group_box(&mut cols[1], t("Umleitungen", "Redirection"), |ui| {
            ui.checkbox(&mut s.webauthn, t("WebAuthn (Windows Hello/FIDO) umleiten", "Redirect WebAuthn (Windows Hello/FIDO)"))
                .on_hover_text(t("Nur bei Verbindungen über mstsc, das eingebettete Steuerelement kann es nicht.", "Only for connections through mstsc, the embedded control does not support it."));
            ui.checkbox(&mut s.cameras, t("Kameras umleiten", "Redirect cameras"));
            ui.checkbox(&mut s.usb_devices, t("USB-Geräte umleiten", "Redirect USB devices"));
        });
        group_box(&mut cols[1], t("Netzwerk", "Network"), |ui| {
            // Das Steuerelement hat dafür keine Eigenschaft (nur die .rdp-Datei)
            let mstsc = !crate::rdp_ax::uses_activex(s);
            ui.add_enabled(mstsc, egui::Checkbox::new(&mut s.udp_transport, t("UDP-Transport erlauben", "Allow UDP transport"))).on_disabled_hover_text(t(
                "Nur bei Verbindungen über mstsc einstellbar. Sonst entscheidet Windows, meist mit UDP.",
                "Only available for connections through mstsc. Otherwise Windows decides, usually with UDP.",
            ));
        });
    });
    group_box(ui, "RemoteApp", |ui| {
        ui.checkbox(&mut s.remoteapp, t("Als RemoteApp starten", "Start as RemoteApp"));
        let on = s.remoteapp;
        caption(ui, t("Programm", "Program"));
        ui.add_enabled(on, egui::TextEdit::singleline(&mut s.remoteapp_program).desired_width(f32::INFINITY).hint_text("||WordPad  /  C:\\Windows\\System32\\notepad.exe"));
        caption(ui, t("Parameter", "Parameters"));
        ui.add_enabled(on, egui::TextEdit::singleline(&mut s.remoteapp_args).desired_width(f32::INFINITY));
    });
}

/// Hinweis, dass diese Einstellungen über mstsc.exe mit .rdp-Datei laufen.
fn mstsc_hint(ui: &mut Ui, app: &App) {
    ui.label(
        RichText::new(t(
            "Startet über mstsc: Windows zeigt dann die Sicherheitswarnung zur .rdp-Datei, und Credential Guard verlangt das Kennwort.",
            "Starts through mstsc: Windows then shows the security warning for the .rdp file, and Credential Guard asks for the password.",
        ))
        .color(app.pal.danger)
        .small(),
    );
}

// ---- PuTTY -----------------------------------------------------------------

fn putty_settings(ui: &mut Ui, s: &mut PuttySettings, enabled: bool, id: &str) {
    // Das eingebaute Terminal ignoriert, was nur PuTTY kann: das steht gespeichert da, ist aber gesperrt
    let builtin = s.uses_builtin();
    ui.add_enabled_ui(enabled, |ui| {
        ui.horizontal(|ui| {
            ui.label(t("Terminal", "Terminal"));
            let mut sel = if builtin { 0u8 } else { 1 };
            let opts = [(0u8, t("Eingebaut", "Built-in").to_string()), (1, "PuTTY".to_string())];
            if ui_util::combo(ui, (id, "putty_term"), 140.0, &mut sel, &opts) {
                s.builtin = Some(sel == 0);
            }
            ui.add_enabled(builtin, egui::Checkbox::new(&mut s.transcript, t("Mitschrift schreiben", "Write transcript"))).on_hover_text(t(
                "Schreibt die Sitzung in eine Textdatei. Das kann nur das eingebaute Terminal.",
                "Writes the session to a text file. Only the built-in terminal can do this.",
            ));
        });
        if s.builtin.is_none() {
            if let Some(why) = s.putty_only() {
                ui.label(RichText::new(tf("Steht auf PuTTY, weil die Einstellungen es brauchen: {}", "Set to PuTTY because the settings need it: {}", &[why])).weak().small());
            }
        }
    });
    ui.add_space(4.0);
    let tab = mem_tabs(
        ui,
        Id::unique((id, "putty_tab")),
        &[t("Allgemein", "General"), t("Logging", "Logging"), t("Aussehen", "Appearance"), t("Erweitert", "Advanced")],
    );
    // Ein PuTTY-Profil gilt nur für PuTTY
    let other = s.profile.is_empty() || builtin;
    tab_page(ui, |ui| match tab {
        0 => {
            ui.add_enabled_ui(enabled, |ui| putty_general(ui, s, id, builtin));
        }
        1 => {
            ui.add_enabled_ui(enabled && other && !builtin, |ui| putty_logging(ui, s, id));
        }
        2 => {
            ui.add_enabled_ui(enabled && other, |ui| putty_look(ui, s, id, builtin));
        }
        _ => {
            let sub = mem_tabs(ui, Id::unique((id, "putty_sub")), &["Terminal", "Keyboard", "Colours", "SSH"]);
            tab_page(ui, |ui| {
                ui.add_enabled_ui(enabled && other, |ui| match sub {
                    0 => ui.add_enabled_ui(!builtin, |ui| putty_terminal(ui, s, id)).inner,
                    1 => ui.add_enabled_ui(!builtin, |ui| putty_keyboard(ui, s, id)).inner,
                    2 => putty_colours(ui, s),
                    _ => putty_ssh(ui, s, builtin),
                });
            });
        }
    });
    if !other && tab != 0 && !builtin {
        ui.label(RichText::new(t("Ein PuTTY-Profil ist gewählt, die Einstellungen kommen aus dem Profil.", "A PuTTY profile is selected, settings come from the profile.")).weak());
    }
}

fn putty_general(ui: &mut Ui, s: &mut PuttySettings, id: &str, builtin: bool) {
    let ssh = s.proto == PuttyProto::Ssh || builtin;
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(t("Protokoll", "Protocol"));
            let opts: Vec<(PuttyProto, String)> = PuttyProto::ALL.iter().map(|p| (*p, p.label().to_string())).collect();
            // Das eingebaute Terminal kann nur SSH: Anzeige fest, der gespeicherte Wert bleibt
            let mut shown = if builtin { PuttyProto::Ssh } else { s.proto };
            ui.add_enabled_ui(!builtin, |ui| {
                if ui_util::combo(ui, (id, "putty_proto"), 110.0, &mut shown, &opts) {
                    s.proto = shown;
                    s.port = s.proto.default_port();
                }
            });
        });
        ui.vertical(|ui| {
            ui.label(t("Port", "Port"));
            ui.add(egui::DragValue::new(&mut s.port).range(1..=65535));
        });
    });
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.add_enabled_ui(ssh && !builtin, |ui| {
                ui.label(t("SSH Version", "SSH version"));
                combo_u8(
                    ui,
                    (id, "putty_sshver"),
                    &mut s.ssh_version,
                    &[(0, t("Nur SSH Version 1", "SSH version 1 only")), (1, t("SSH Version 1", "SSH version 1")), (2, t("SSH Version 2", "SSH version 2")), (3, t("Nur SSH Version 2", "SSH version 2 only"))],
                    140.0,
                );
            });
        });
        ui.vertical(|ui| {
            ui.add_space(16.0);
            ui.add_enabled(ssh, egui::Checkbox::new(&mut s.compression, t("SSH Komprimierung", "SSH compression")));
        });
    });
    ui.add_enabled_ui(!builtin, |ui| putty_general_putty(ui, s, id));
}

/// Was nur PuTTY kann: Profil, eigene Befehlszeile, Windows-OpenSSH.
fn putty_general_putty(ui: &mut Ui, s: &mut PuttySettings, id: &str) {
    caption(ui, t("Profil", "Profile"));
    let pid = Id::unique((id, "putty_profiles"));
    let profiles: Vec<String> = ui.ctx().data_mut(|d| d.get_temp_mut_or_insert_with(pid, crate::proto_other::putty_profiles).clone());
    let mut opts: Vec<(String, String)> = vec![(String::new(), t("Nicht verwenden", "Do not use").to_string())];
    opts.extend(profiles.iter().map(|p| (p.clone(), p.clone())));
    if !s.profile.is_empty() && !profiles.contains(&s.profile) {
        opts.push((s.profile.clone(), format!("{} ({})", s.profile, t("nicht gefunden", "not found"))));
    }
    let w = full_w(ui);
    ui_util::combo(ui, (id, "putty_profile"), w, &mut s.profile, &opts);
    ui.add_space(4.0);
    ui.checkbox(&mut s.own_cmdline, t("Eigene Commandline verwenden", "Use own command line"));
    ui.add_enabled(
        s.own_cmdline,
        egui::TextEdit::singleline(&mut s.cmdline).desired_width(f32::INFINITY).hint_text("-ssh %username%@%hostname% -P 22"),
    );
    ui.add_space(4.0);
    ui.checkbox(&mut s.use_openssh, t("Windows OpenSSH statt PuTTY verwenden", "Use Windows OpenSSH instead of PuTTY"));
}

fn putty_logging(ui: &mut Ui, s: &mut PuttySettings, id: &str) {
    let w = full_w(ui);
    caption(ui, t("Sitzung protokollieren", "Session logging"));
    combo_u8(
        ui,
        (id, "putty_log"),
        &mut s.log_mode,
        &[
            (0, t("Deaktiviert", "Disabled")),
            (1, t("Druckbare Ausgaben", "Printable output")),
            (2, t("Alle Session Ausgaben", "All session output")),
            (3, t("SSH Packete", "SSH packets")),
            (4, t("SSH Packete & RAW Daten", "SSH packets and raw data")),
        ],
        w,
    );
    caption(ui, t("Dateipfad", "File path"));
    ui.horizontal(|ui| {
        let tw = (ui.available_width() - 110.0).max(80.0);
        ui.add(egui::TextEdit::singleline(&mut s.log_file).desired_width(tw).hint_text("putty.log"));
        if ui.button("...").clicked() {
            let name = if s.log_file.is_empty() { "putty.log".to_string() } else { s.log_file.clone() };
            if let Some(p) = rfd::FileDialog::new().add_filter("Log (*.log)", &["log"]).add_filter(t("Alle Dateien (*.*)", "All files (*.*)"), &["*"]).set_file_name(name).save_file() {
                s.log_file = p.display().to_string();
            }
        }
        ui.menu_button(t("Einfügen", "Insert"), |ui| {
            for (tok, name) in [("&Y", t("Jahr", "Year")), ("&M", t("Monat", "Month")), ("&D", t("Tag", "Day")), ("&T", t("Uhrzeit", "Time")), ("&H", t("Hostname", "Host name"))] {
                let label = format!("{tok}  {name}");
                if ui.button(label).clicked() {
                    s.log_file.push_str(tok);
                    ui.close();
                }
            }
        });
    });
    caption(ui, t("Dateiverhalten", "If the file exists"));
    combo_u8(
        ui,
        (id, "putty_logclash"),
        &mut s.log_exists,
        &[(0, t("Immer anhängen", "Always append")), (1, t("Immer überschreiben", "Always overwrite")), (2, t("Vorher fragen", "Ask first"))],
        w,
    );
    ui.add_space(4.0);
    ui.checkbox(&mut s.log_omit_password, t("Bekannte SSH Kennwortfelder nicht aufzeichnen", "Omit known password fields"));
    ui.checkbox(&mut s.log_omit_data, t("Session Daten nicht aufzeichnen", "Omit session data"));
    ui.checkbox(&mut s.log_flush, t("Logdatei automatisch speichern", "Flush log file frequently"));
}

fn putty_look(ui: &mut Ui, s: &mut PuttySettings, id: &str, builtin: bool) {
    caption(ui, t("Schriftart", "Font"));
    ui.horizontal(|ui| {
        let w = (ui.available_width() - 150.0).max(80.0);
        ui.add(egui::TextEdit::singleline(&mut s.font).desired_width(w));
        ui.add(egui::DragValue::new(&mut s.font_size).range(6..=72).suffix(" pt"));
        // Fett, Qualität und Mauszeiger liest nur PuTTY, das eingebaute Terminal nicht
        ui.add_enabled(!builtin, egui::Checkbox::new(&mut s.font_bold, t("Fett", "Bold")));
    });
    ui.add_enabled_ui(!builtin, |ui| {
        caption(ui, t("Qualität", "Quality"));
        combo_u8(
            ui,
            (id, "putty_fq"),
            &mut s.font_quality,
            &[(0, t("Standard", "Default")), (1, t("Mit Antialiasing", "Antialiased")), (2, t("Ohne Antialiasing", "Non-antialiased")), (3, "ClearType")],
            200.0,
        );
    });
    ui.add_space(4.0);
    ui.add_enabled(!builtin, egui::Checkbox::new(&mut s.hide_mouse, t("Mauszeiger beim Tippen ausblenden", "Hide mouse pointer when typing")));
    ui.checkbox(&mut s.cursor_blink, t("Cursor blinken", "Cursor blinks"));
    caption(ui, t("Art", "Cursor type"));
    combo_u8(
        ui,
        (id, "putty_cur"),
        &mut s.cursor_type,
        &[(0, t("Block (Standard)", "Block (default)")), (1, t("Unterstrich", "Underline")), (2, t("Vertikale Linie", "Vertical line"))],
        200.0,
    );
}

fn putty_terminal(ui: &mut Ui, s: &mut PuttySettings, id: &str) {
    ui.checkbox(&mut s.auto_wrap, t("Automatischer Umbruch am Zeilenende", "Auto wrap mode initially on"));
    ui.checkbox(&mut s.dec_origin, t("DEC Origin Mode von Anfang an", "DEC Origin Mode initially on"));
    ui.checkbox(&mut s.cr_implies_lf, t("Bei jedem LF auch ein CR", "Implicit CR in every LF"));
    ui.checkbox(&mut s.lf_implies_cr, t("Bei jedem CR auch ein LF", "Implicit LF in every CR"));
    ui.checkbox(&mut s.bce, t("Bildschirm mit der Hintergrundfarbe löschen", "Use background colour to erase screen"));
    ui.checkbox(&mut s.blink_text, t("Blinkenden Text erlauben", "Enable blinking text"));
    caption(ui, t("Antwort auf ^E", "Answerback to ^E"));
    ui.add(egui::TextEdit::singleline(&mut s.answerback).desired_width(220.0));
    let opts = [(0u8, t("Immer an", "Force on")), (1, t("Immer aus", "Force off")), (2, t("Automatisch", "Auto"))];
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(t("Lokales Echo", "Local echo"));
            combo_u8(ui, (id, "putty_echo"), &mut s.local_echo, &opts, 120.0);
        });
        ui.vertical(|ui| {
            ui.label(t("Lokales Bearbeiten der Zeile", "Local line editing"));
            combo_u8(ui, (id, "putty_edit"), &mut s.local_edit, &opts, 120.0);
        });
    });
    caption(ui, t("Drucker", "Printer"));
    ui.add(egui::TextEdit::singleline(&mut s.printer).desired_width(220.0).hint_text(t("Kein Drucker", "None (printing disabled)")));
}

fn putty_keyboard(ui: &mut Ui, s: &mut PuttySettings, id: &str) {
    let w = 160.0;
    egui::Grid::new((id, "putty_kbd")).num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
        ui.label(t("Rücktaste", "Backspace key"));
        combo_u8(ui, (id, "putty_bs"), &mut s.backspace, &[(0, "Control-H"), (1, "Control-? (127)")], w);
        ui.end_row();
        ui.label(t("Pos1 und Ende", "Home and End keys"));
        combo_u8(ui, (id, "putty_home"), &mut s.home_end, &[(0, "Standard"), (1, "rxvt")], w);
        ui.end_row();
        ui.label(t("Funktionstasten und Ziffernblock", "Function keys and keypad"));
        combo_u8(ui, (id, "putty_fn"), &mut s.function_keys, &[(0, "ESC[n~"), (1, "Linux"), (2, "Xterm R6"), (4, "VT400"), (5, "VT100+"), (6, "SCO")], w);
        ui.end_row();
        ui.label(t("Pfeiltasten beim Start", "Initial state of cursor keys"));
        combo_u8(ui, (id, "putty_ck"), &mut s.app_cursor_keys, &[(0, "Normal"), (1, "Application")], w);
        ui.end_row();
        ui.label(t("Ziffernblock beim Start", "Initial state of numeric keypad"));
        combo_u8(ui, (id, "putty_np"), &mut s.keypad, &[(0, "Normal"), (1, "Application"), (2, "NetHack")], w);
        ui.end_row();
    });
    ui.add_space(4.0);
    ui.checkbox(&mut s.altgr_compose, t("AltGr als Compose-Taste", "AltGr acts as Compose key"));
    ui.checkbox(&mut s.ctrl_alt_differs, t("Strg+Alt ist nicht dasselbe wie AltGr", "Control-Alt is different from AltGr"));
}

/// `PUTTY_COLOUR_NAMES` auf Deutsch, gleiche Reihenfolge
const PUTTY_COLOUR_NAMES_DE: [&str; PUTTY_COLOUR_NAMES.len()] = [
    "Vordergrund", "Vordergrund fett", "Hintergrund", "Hintergrund fett", "Text unter dem Cursor", "Cursor",
    "ANSI Schwarz", "ANSI Schwarz fett", "ANSI Rot", "ANSI Rot fett", "ANSI Grün", "ANSI Grün fett", "ANSI Gelb", "ANSI Gelb fett",
    "ANSI Blau", "ANSI Blau fett", "ANSI Magenta", "ANSI Magenta fett", "ANSI Cyan", "ANSI Cyan fett", "ANSI Weiß", "ANSI Weiß fett",
];

fn putty_colours(ui: &mut Ui, s: &mut PuttySettings) {
    if s.colours.len() < PUTTY_DEFAULT_COLOURS.len() {
        let n = s.colours.len();
        s.colours.extend_from_slice(&PUTTY_DEFAULT_COLOURS[n..]);
    }
    ui.checkbox(&mut s.ansi_colours, t("Terminal darf ANSI-Farben setzen", "Allow terminal to specify ANSI colours"));
    ui.checkbox(&mut s.xterm256, t("Terminal darf die 256 Farben von xterm benutzen", "Allow terminal to use xterm 256-colour mode"));
    ui.checkbox(&mut s.bold_colour, t("Fetter Text in anderer Farbe", "Bolded text is a different colour"));
    ui.checkbox(&mut s.logical_palette, t("Logische Paletten versuchen", "Attempt to use logical palettes"));
    ui.checkbox(&mut s.system_colours, t("Systemfarben benutzen", "Use system colours"));
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(t("Farbe zum Ändern wählen:", "Select a colour to adjust:"));
        row_rtl(ui, |ui| {
            if ui.button(t("Standardfarben", "Default colours")).clicked() {
                s.colours = PUTTY_DEFAULT_COLOURS.to_vec();
            }
        });
    });
    egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
        egui::Grid::new("putty_colours").num_columns(4).spacing([10.0, 3.0]).show(ui, |ui| {
            for (i, name) in PUTTY_COLOUR_NAMES.iter().enumerate() {
                if let Some(c) = s.colours.get_mut(i) {
                    egui::color_picker::color_edit_button_srgb(ui, c);
                    ui.label(t(PUTTY_COLOUR_NAMES_DE[i], name));
                }
                if i % 2 == 1 {
                    ui.end_row();
                }
            }
        });
    });
}

fn putty_ssh(ui: &mut Ui, s: &mut PuttySettings, builtin: bool) {
    ui.horizontal(|ui| {
        ui.label(t("Keepalive alle (Sekunden, 0 = aus)", "Keepalive every (seconds, 0 = off)"));
        ui.add(egui::DragValue::new(&mut s.keepalive).range(0..=3600));
    });
    ui.add_enabled_ui(!builtin, |ui| {
        ui.checkbox(&mut s.x11_forward, t("X11-Weiterleitung aktivieren", "Enable X11 forwarding"));
        ui.checkbox(&mut s.agent_forward, t("Agent-Weiterleitung aktivieren", "Allow agent forwarding"));
        caption(ui, t("Lokale Portweiterleitungen (eine je Zeile, Port:Ziel:Port)", "Local port forwardings (one per line, port:target:port)"));
        ui.add(egui::TextEdit::multiline(&mut s.local_forwards).desired_rows(4).desired_width(f32::INFINITY).hint_text("8080:intranet:80"));
    });
}

// ---- VNC -------------------------------------------------------------------

fn vnc_settings(ui: &mut Ui, reveal: Secret, s: &mut VncSettings, enabled: bool, id: &str) {
    let tab_key = Id::unique((id, "vnc_tab"));
    // Auswahl und zugleich der Reiter mit den Werten dazu
    let mut app = if s.builtin { 0usize } else { 1 + s.app as usize };
    if ui.ctx().data(|d| d.get_temp::<usize>(tab_key)).is_none() {
        mem_set(ui, tab_key, app);
    }
    ui.add_enabled_ui(enabled, |ui| {
        caption(ui, t("VNC-Anwendung", "VNC application"));
        let w = full_w(ui);
        if ui_util::combo(ui, (id, "vnc_app"), w, &mut app, &[(0, t("Eingebaut", "Built-in").to_string()), (1, "TightVNC".to_string()), (2, "UltraVNC".to_string())]) {
            s.builtin = app == 0;
            // Eingebaut lässt `app` stehen: das startet ein älteres Programm
            match app {
                1 => s.app = VncApp::TightVnc,
                2 => s.app = VncApp::UltraVnc,
                _ => {}
            }
            mem_set(ui, tab_key, app);
        }
    });
    ui.add_space(4.0);
    let tab = mem_tabs(ui, tab_key, &[t("Eingebaut", "Built-in"), "TightVNC", "UltraVNC", t("Allgemein", "General")]);
    tab_page(ui, |ui| match tab {
        0 => {
            ui.add_enabled_ui(enabled && app == 0, |ui| vnc_builtin(ui, reveal, s, id));
        }
        1 => {
            ui.add_enabled_ui(enabled && app == 1, |ui| vnc_client(ui, s, false, id));
        }
        2 => {
            ui.add_enabled_ui(enabled && app == 2, |ui| vnc_client(ui, s, true, id));
        }
        _ => {
            ui.add_enabled_ui(enabled && app != 0, |ui| {
                ui.horizontal(|ui| {
                    ui.label(t("Minimale Wartezeit in Sekunden", "Minimum wait time in seconds"));
                    ui.add(egui::DragValue::new(&mut s.min_wait).range(1..=60));
                });
            });
        }
    });
}

fn vnc_builtin(ui: &mut Ui, reveal: Secret, s: &mut VncSettings, id: &str) {
    egui::Grid::new((id, "vnc_grid", "builtin")).num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(t("Port", "Port"));
            ui.add(egui::DragValue::new(&mut s.port).range(1..=65535));
        });
        ui.checkbox(&mut s.disable_clipboard, t("Zwischenablage deaktivieren", "Disable clipboard")).on_hover_text(t(
            "Sonst geht kopierter Text in beide Richtungen mit, solange die Sitzung den Fokus hat.",
            "Otherwise copied text goes both ways while the session has the focus.",
        ));
        ui.end_row();
        ui.label("");
        ui.add_enabled(!s.disable_clipboard, egui::Checkbox::new(&mut s.clipboard_utf8, t("Zwischenablage als UTF-8 senden (z.B. Krfb)", "Send clipboard as UTF-8 (e.g. Krfb)"))).on_hover_text(t(
            "Für Server, bei denen Umlaute falsch ankommen. Schickt der Server selbst UTF-8, merkt Remoteject es auch ohne Haken.",
            "For servers where special characters arrive garbled. If the server itself sends UTF-8, Remoteject notices without the tick.",
        ));
        ui.end_row();
        ui.checkbox(&mut s.ultra_directx, t("An den Tab anpassen", "Fit to tab")).on_hover_text(t("Das Bild wird auf die Größe des Tabs skaliert.", "The picture is scaled to the size of the tab."));
        ui.checkbox(&mut s.resize_server, t("Auflösung des Servers mitändern", "Change resolution of the server")).on_hover_text(t(
            "Der Server bekommt die Größe des Tabs als Auflösung, wenn er das kann. Nicht bei \"Nur ansehen\".",
            "The server gets the size of the tab as its resolution if it supports this. Not with \"View only\".",
        ));
        ui.end_row();
        ui.checkbox(&mut s.shared, t("Geteilte Sitzung", "Shared session")).on_hover_text(t("Ohne Haken trennt der Server andere Viewer beim Verbinden.", "Without the tick the server disconnects other viewers on connecting."));
        ui.checkbox(&mut s.view_only, t("Nur ansehen", "View only"));
        ui.end_row();
        ui.checkbox(&mut s.custom_quality, t("JPEG Qualität", "JPEG quality"));
        ui.add_enabled(s.custom_quality, egui::Slider::new(&mut s.quality, 0..=9));
        ui.end_row();
        ui.checkbox(&mut s.custom_compression, t("Kompression", "Compression"));
        ui.add_enabled(s.custom_compression, egui::Slider::new(&mut s.compression, 0..=9));
        ui.end_row();
    });
    ui.add_space(4.0);
    vnc_tunnel(ui, reveal, s);
    ui.add_space(6.0);
    let (glyph, text) = if !s.ssh_tunnel {
        (
            Glyph::Warning,
            t(
                "Nicht verschlüsselt: Bild und Eingaben gehen offen durchs Netz, auch Kennwörter, die in der Sitzung getippt werden. Je nach Server gilt das auch für die Anmeldung, davor wird dann gefragt.",
                "Not encrypted: picture and input cross the network in the clear, including passwords typed in the session. Depending on the server this includes the sign-in, you are asked first in that case.",
            ),
        )
    } else if s.ssh_host.trim().is_empty() {
        (Glyph::Shield, t("Verschlüsselt: Bild und Eingaben gehen durch den SSH-Tunnel. Der VNC-Server muss nur noch lokal (127.0.0.1) lauschen.", "Encrypted: picture and input go through the SSH tunnel. The VNC server only needs to listen locally (127.0.0.1)."))
    } else {
        (Glyph::Shield, t("Verschlüsselt bis zum SSH-Host. Ist der VNC-Server ein anderer Rechner, ist die Strecke dahinter offen, je nach Server auch die Anmeldung.", "Encrypted up to the SSH host. If the VNC server is a different machine, the stretch behind it is in the clear, depending on the server including the sign-in."))
    };
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
        crate::icons::paint(ui.painter(), r, glyph, ui.visuals().dark_mode);
        ui.add(egui::Label::new(text).wrap());
    });
}

/// SSH-Tunnel des eingebauten Viewers (`vnc::ssh`).
fn vnc_tunnel(ui: &mut Ui, reveal: Secret, s: &mut VncSettings) {
    group_box(ui, t("SSH-Tunnel", "SSH tunnel"), |ui| {
        ui.checkbox(&mut s.ssh_tunnel, t("Über einen SSH-Tunnel verbinden", "Connect through an SSH tunnel")).on_hover_text(t(
            "Nimmt ssh.exe von Windows. Es gelten known_hosts und ssh-Konfiguration des Windows-Benutzers.",
            "Uses ssh.exe from Windows with the known_hosts and ssh configuration of the Windows user.",
        ));
        let on = s.ssh_tunnel;
        ui.columns(3, |c| {
            c[0].label(t("SSH-Host", "SSH host"));
            c[0].add_enabled(on, egui::TextEdit::singleline(&mut s.ssh_host).desired_width(f32::INFINITY).hint_text(t("wie die Verbindung", "same as connection")));
            c[1].label(t("SSH-Port", "SSH port"));
            c[1].add_enabled(on, egui::DragValue::new(&mut s.ssh_port).range(1..=65535)).on_hover_text(t(
                "Bei 22 geht ein Port aus der ssh-Konfiguration vor.",
                "With 22, a port from the ssh configuration takes precedence.",
            ));
            c[2].label(t("Benutzername", "User name"));
            c[2].add_enabled(on, egui::TextEdit::singleline(&mut s.ssh_user).desired_width(f32::INFINITY).hint_text(t("Windows-Benutzer", "Windows user")));
        });
        ui.columns(2, |c| {
            c[0].label(t("Schlüsseldatei (OpenSSH)", "Key file (OpenSSH)"));
            row_rtl(&mut c[0], |ui| {
                if ui.add_enabled(on, egui::Button::new("...")).on_hover_text(t("Wählen", "Choose")).clicked() {
                    if let Some(p) = pick_file(&[(t("Alle Dateien (*.*)", "All files (*.*)"), &["*"])]) {
                        s.ssh_key_file = p;
                    }
                }
                let w = ui.available_width().max(60.0);
                ui.add_enabled(on, egui::TextEdit::singleline(&mut s.ssh_key_file).desired_width(w).hint_text(t("leer: Agent, ~/.ssh oder Kennwort", "empty: agent, ~/.ssh or password")));
            });
            c[1].label(if s.ssh_key_file.trim().is_empty() { t("Kennwort", "Password") } else { t("Passphrase des Schlüssels", "Passphrase of the key") });
            secret_field(&mut c[1], reveal, &mut s.ssh_password, on, f32::INFINITY, None).on_hover_text(t(
                "Leer: Remoteject fragt beim Verbinden, wenn ssh danach verlangt.",
                "Empty: Remoteject asks on connecting if ssh requires it.",
            ));
        });
    });
}

fn vnc_client(ui: &mut Ui, s: &mut VncSettings, ultra: bool, id: &str) {
    let w = 200.0;
    egui::Grid::new((id, "vnc_grid", ultra)).num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(t("Port", "Port"));
            ui.add(egui::DragValue::new(&mut s.port).range(1..=65535));
        });
        ui.checkbox(&mut s.disable_clipboard, t("Zwischenablage deaktivieren", "Disable clipboard"));
        ui.end_row();
        ui.checkbox(&mut s.shared, t("Sitzung mit anderen teilen", "Shared session"));
        ui.checkbox(&mut s.swap_mouse, t("Mausbutton vertauschen", "Swap mouse buttons"));
        ui.end_row();
        if ultra {
            ui.checkbox(&mut s.ultra_directx, t("An Fenstergröße anpassen", "Fit to window size"));
        } else {
            ui.checkbox(&mut s.colors256, t("256 Farben", "256 colors"));
        }
        ui.checkbox(&mut s.view_only, t("Nur ansehen", "View only"));
        ui.end_row();
        ui.checkbox(&mut s.custom_quality, t("JPEG Qualität", "JPEG quality"));
        ui.add_enabled(s.custom_quality, egui::Slider::new(&mut s.quality, 0..=9));
        ui.end_row();
        ui.checkbox(&mut s.custom_compression, t("Kompression", "Compression"));
        ui.add_enabled(s.custom_compression, egui::Slider::new(&mut s.compression, 0..=9));
        ui.end_row();
        ui.label(t("Kodierung", "Encoding"));
        if ultra {
            combo_u8(
                ui,
                (id, "vnc_uenc"),
                &mut s.ultra_encoding,
                &[(0, "Raw"), (2, "Rre"), (4, "Corre"), (5, "Hextile"), (6, "Zlib"), (7, "Tight"), (8, "Zlibhex"), (9, "Ultra"), (10, "U2"), (16, "Zrle"), (17, "Zywrle")],
                w,
            );
        } else {
            combo_u8(ui, (id, "vnc_tenc"), &mut s.tight_encoding, &[(0, "Raw"), (5, "Hextile"), (6, "Rre"), (7, "Tight"), (16, "Zrle")], w);
        }
        ui.end_row();
        ui.label(t("Lokaler Mauscursor", "Local cursor"));
        combo_u8(
            ui,
            (id, "vnc_track", ultra),
            &mut s.cursor_tracking,
            &[
                (0, t("Zeige Remote-Cursor", "Show remote cursor")),
                (1, t("Mauszeiger steuern können", "Let remote server deal with cursor")),
                (2, t("Remote-Cursor nicht anzeigen", "Do not show remote cursor")),
            ],
            w,
        );
        ui.end_row();
        ui.label(t("Maus Cursor", "Mouse cursor"));
        combo_u8(
            ui,
            (id, "vnc_curtype", ultra),
            &mut s.cursor_type,
            &[(0, t("Unsichtbar", "Invisible")), (1, t("Normal", "Normal")), (2, t("Pfeil", "Arrow")), (3, t("Kleiner Punkt", "Small dot"))],
            w,
        );
        ui.end_row();
        if ultra {
            ui.label(t("Farbtiefe", "Color depth"));
            combo_u8(
                ui,
                (id, "vnc_ucol"),
                &mut s.ultra_colors,
                &[
                    (0, t("Alle Farben", "Full colors")),
                    (1, t("256 Farben", "256 colors")),
                    (2, t("64 Farben", "64 colors")),
                    (3, t("8 Farben", "8 colors")),
                    (4, t("Graustufen 8 Farben", "8 grey colors")),
                    (5, t("Graustufen 4 Farben", "4 grey colors")),
                    (6, t("Schwarz\\Weiß", "Black and white")),
                ],
                w,
            );
            ui.end_row();
            ui.checkbox(&mut s.ultra_toolbar, t("Toolbar anzeigen", "Show toolbar"));
            ui.checkbox(&mut s.auto_scaling, t("Automatische Skalierung", "Automatic scaling"));
            ui.end_row();
        }
    });
    ui.add_space(4.0);
    ui.checkbox(&mut s.use_own_file, t("VNC Datei", "VNC file"));
    ui.horizontal(|ui| {
        let tw = (ui.available_width() - 40.0).max(80.0);
        ui.add_enabled(s.use_own_file, egui::TextEdit::singleline(&mut s.own_file).desired_width(tw));
        if ui.add_enabled(s.use_own_file, egui::Button::new("...")).clicked() {
            if let Some(p) = pick_file(&[(t("VNC Dateien (*.vnc)", "VNC files (*.vnc)"), &["vnc"]), (t("Alle Dateien (*.*)", "All files (*.*)"), &["*"])]) {
                s.own_file = p;
            }
        }
    });
}

// ---- Web -------------------------------------------------------------------

fn web_settings(ui: &mut Ui, s: &mut WebSettings, enabled: bool, id: &str) {
    ui.add_enabled_ui(enabled, |ui| {
        let w = full_w(ui);
        // "Vollbild" aus alten Beständen lief schon immer im Tab
        if s.display > 1 {
            s.display = 0;
        }
        caption(ui, t("Anzeigen", "Display"));
        combo_u8(
            ui,
            (id, "web_disp"),
            &mut s.display,
            &[(0, t("Tab", "Tab")), (1, t("Fenster (Standardbrowser)", "Window (default browser)"))],
            w,
        );
        caption(ui, t("Popup Handling", "Popup handling"));
        combo_u8(
            ui,
            (id, "web_popup"),
            &mut s.popup,
            &[(0, t("Normalmodus", "Normal")), (1, t("Blockieren", "Block")), (2, t("Neues Fenster", "New window")), (3, t("Neuer Tab", "New tab"))],
            w,
        );
        ui.add_space(4.0);
        ui.add_enabled(s.display == 0, egui::Checkbox::new(&mut s.address_bar, crate::webbar::show_label()))
            .on_hover_text(t(
                "Über der Seite steht ihre Adresse, dazu Zurück, Vor und Aktualisieren. Im offenen Tab geht das auch mit Rechtsklick auf den Tab.",
                "Shows the address above the page, with Back, Forward and Reload. In an open tab, right-clicking the tab does the same.",
            ))
            .on_disabled_hover_text(t("Der Standardbrowser hat seine eigene Adressleiste.", "The default browser has its own address bar."));
        ui.checkbox(&mut s.ignore_cert_errors, t("Zertifikatsfehler ignorieren", "Ignore certificate errors"))
            .on_hover_text(t("Seiten mit selbstsigniertem, abgelaufenem oder unpassendem Zertifikat ohne Warnung öffnen, etwa die Weboberfläche von Switches oder iLO.", "Open pages with a self-signed, expired or mismatching certificate without a warning, e.g. the web interface of switches or iLO."));
        ui.checkbox(&mut s.private_mode, t("In privater Sitzung starten", "Start in private session")).on_hover_text(t(
            "InPrivate: Anmeldungen, Cookies und Verlauf bleiben nur bis zum Schließen des Tabs und gelten nicht für andere Web-Tabs.",
            "InPrivate: sign-ins, cookies and history only last until the tab is closed and are not shared with other web tabs.",
        ));
        ui.add_enabled(!s.private_mode, egui::Checkbox::new(&mut s.clear_on_close, t("Cache löschen nach dem Schließen", "Clear cache after closing"))).on_hover_text(t(
            "Beim Schließen des Tabs den Browser-Cache sowie Cookies und gespeicherte Daten dieser Seite löschen. Andere Web-Tabs bleiben angemeldet.",
            "On closing the tab, clear the browser cache plus cookies and stored data of this site. Other web tabs stay signed in.",
        )).on_disabled_hover_text(t("Bei privater Sitzung wird ohnehin nichts gespeichert.", "A private session stores nothing anyway."));
    });
}

// ---- Externe Anwendung -----------------------------------------------------

fn extapp_settings(ui: &mut Ui, s: &mut ExtAppSettings, enabled: bool, _id: &str) {
    ui.add_enabled_ui(enabled, |ui| {
        caption(ui, t("Programm", "Program"));
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 92.0).max(60.0);
            ui.add(egui::TextEdit::singleline(&mut s.program).desired_width(w));
            if ui_util::icon_button(ui, Glyph::Open, t("Wählen", "Choose"), enabled).clicked() {
                if let Some(p) = pick_file(&exe_filters()) {
                    if s.workdir.trim().is_empty() {
                        if let Some(d) = std::path::Path::new(&p).parent() {
                            s.workdir = d.display().to_string();
                        }
                    }
                    s.program = p;
                }
            }
        });
        caption(ui, t("Arbeitsverzeichnis", "Working directory"));
        ui_util::path_picker(ui, &mut s.workdir, true, enabled, t("Wählen", "Choose"));
        caption(ui, t("Parameter", "Parameters"));
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 92.0).max(60.0);
            ui.add(egui::TextEdit::singleline(&mut s.params).desired_width(w));
            ui.menu_button(t("Einfügen", "Insert"), |ui| {
                for tok in ["%hostname%", "%name%", "%username%", "%password%", "%domain%"] {
                    if ui.button(tok).clicked() {
                        s.params.push_str(tok);
                        ui.close();
                    }
                }
            });
        });
        ui.label(RichText::new(t("Platzhalter: %hostname% %name% %username% %password% %domain%", "Placeholders: %hostname% %name% %username% %password% %domain%")).weak());
        ui.add_space(4.0);
        ui.checkbox(&mut s.integrate, t("Versuche zu integrieren", "Try to integrate"));
        if s.max_wait < 10 {
            s.max_wait = 10;
        }
        ui.add_enabled_ui(s.integrate, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(t("Minimale Wartezeit (sek)", "Minimum wait time (sec)"));
                    ui.add(egui::DragValue::new(&mut s.min_wait).range(0..=600));
                });
                ui.add_space(20.0);
                ui.vertical(|ui| {
                    ui.label(t("Maximale Wartezeit (sek)", "Maximum wait time (sec)"));
                    ui.add(egui::DragValue::new(&mut s.max_wait).range(10..=3600));
                });
            });
        });
    });
}

// ---------------------------------------------------------------------------
// Anmeldedaten je Protokoll

/// Editor für Anmeldedaten. `at`: Ordner der Verbindung bzw.
/// Bereich der Zugangsdaten, entscheidet über Kennwortfelder (`App::may_reveal_in`).
pub fn edit_credential(ui: &mut Ui, app: &App, cred: &mut Credential, enabled: bool, id: &str, at: &str) {
    credential_rows(ui, app, cred, enabled, id, at, true);
}

/// Webverbindung mit geerbten oder Gruppenanmeldedaten `cred`: die stehen gesperrt da, die
/// Formularfelder lassen sich für diese Verbindung überstimmen (`own`).
pub fn web_form_override(ui: &mut Ui, app: &App, mut cred: Credential, own: &mut Option<WebForm>, enabled: bool, id: &str, at: &str) {
    credential_rows(ui, app, &mut cred, false, id, at, false);
    ui.add_space(8.0);
    let mut on = own.is_some();
    let r = ui.add_enabled(enabled, egui::Checkbox::new(&mut on, t("Eigene Formularfelder für diese Verbindung", "Own form fields for this connection"))).on_hover_text(t(
        "Benutzer, Kennwort und OTP kommen weiter aus den Anmeldedaten. Nur wie die Seite ausgefüllt wird, gilt dann allein für diese Verbindung.",
        "User, password and OTP still come from the credentials. Only how the page is filled in then applies to this connection alone.",
    ));
    if r.changed() {
        // Angefangen wird mit dem, was bisher galt
        *own = on.then(|| WebForm::of(&cred.extra));
    }
    if let Some(form) = own.as_ref() {
        form.apply(&mut cred.extra);
    }
    ui.push_id(("web_form", id), |ui| ui.add_enabled_ui(enabled && own.is_some(), |ui| web_form(ui, &mut cred, id)));
    if let Some(form) = own.as_mut().filter(|_| enabled) {
        *form = WebForm::of(&cred.extra);
    }
}

/// Wie eine Webseite ausgefüllt wird (`WebForm`).
fn web_form(ui: &mut Ui, cred: &mut Credential, id: &str) {
    ui.checkbox(&mut cred.extra.web_auto_submit, t("Automatisch bestätigen (Enter)", "Submit automatically (Enter)"));
    web_advanced(ui, cred, id);
}

/// `form`: bei Webseiten auch die Formularfelder.
fn credential_rows(ui: &mut Ui, app: &App, cred: &mut Credential, enabled: bool, id: &str, at: &str, form: bool) {
    let reveal = Secret::at(app, at);
    ui.push_id(("cred_edit", id), |ui| {
        ui.add_enabled_ui(enabled, |ui| match cred.protocol {
            Protocol::Rdp => {
                caption(ui, t("Benutzername", "User name"));
                ui_util::text_full(ui, &mut cred.username, true);
                password_row(ui, app, reveal, cred);
                caption(ui, t("Domäne", "Domain"));
                ui_util::text_full(ui, &mut cred.domain, true);
            }
            Protocol::Ftp | Protocol::WebDav => {
                caption(ui, t("Benutzername", "User name"));
                ui_util::text_full(ui, &mut cred.username, true);
                password_row(ui, app, reveal, cred);
            }
            Protocol::Putty | Protocol::Sftp => {
                caption(ui, t("Benutzername", "User name"));
                ui_util::text_full(ui, &mut cred.username, true);
                password_row(ui, app, reveal, cred);
                ssh_key_row(ui, app, cred, enabled, id);
            }
            Protocol::Vnc => {
                // Nur für Server mit Benutzeranmeldung; TightVNC und UltraVNC bekommen ihn nicht
                caption(ui, t("Benutzername (nur wenn der Server einen verlangt)", "User name (only if the server requires one)"));
                ui_util::text_full(ui, &mut cred.username, true);
                password_row(ui, app, reveal, cred);
            }
            Protocol::Web => {
                caption(ui, t("Benutzername", "User name"));
                ui_util::text_full(ui, &mut cred.username, true);
                password_row(ui, app, reveal, cred);
                otp_row(ui, app, reveal, cred);
                if form {
                    ui.add_space(4.0);
                    web_form(ui, cred, id);
                }
            }
            Protocol::ExtApp => {
                caption(ui, t("Benutzername", "User name"));
                ui_util::text_full(ui, &mut cred.username, true);
                password_row(ui, app, reveal, cred);
            }
        });
    });
}

/// Anmeldedaten einer Webseite, was selten gebraucht wird: eingeklappt, solange nichts davon
/// geändert ist, sonst mit der Zahl der Abweichungen im Titel.
fn web_advanced(ui: &mut Ui, cred: &mut Credential, id: &str) {
    let changed = web_changed(&cred.extra);
    let title = match changed {
        0 => t("Erweitert", "Advanced").to_string(),
        n => tf("Erweitert ({} angepasst)", "Advanced ({} adjusted)", &[&n.to_string()]),
    };
    // Eine laufende oder fertige Erkennung schreibt in die Felder darin
    #[cfg(windows)]
    let force = crate::web::detect_pending(id) || std::env::var_os("REMOTEJECT_WEB_ADVANCED").is_some();
    #[cfg(not(windows))]
    let force = false;
    ui.add_space(4.0);
    egui::CollapsingHeader::new(title).id_salt((id, "web_advanced")).open(force.then_some(true)).show_unindented(ui, |ui| {
        caption(ui, t("Authentifizierungs Modus", "Authentication mode"));
        combo_u8(
            ui,
            (id, "web_auth"),
            &mut cred.extra.web_auth_mode,
            &[(0, t("Unbekannt", "Unknown")), (1, t("Standardauthentifizierung", "Basic authentication")), (2, t("Formularbasiert", "Form based"))],
            250.0,
        );
        let ids = cred.extra.web_auth_mode != 1;
        #[cfg(windows)]
        detect_row(ui, cred, id, ids);
        let info_key = Id::unique((id, "web_info"));
        caption(ui, t("Formular - ElementID", "Form - element ID"));
        ui.horizontal(|ui| {
            ui.add_enabled(ids, egui::TextEdit::singleline(&mut cred.extra.web_form_element).desired_width(250.0).hint_text(t("leer: ganze Seite", "empty: whole page")));
            ui.add_space(8.0);
            if ui.link(t("Was ist das?", "What is this?")).clicked() {
                mem_set(ui, info_key, true);
            }
        });
        caption(ui, t("Benutzer - ElementID", "User - element ID"));
        ui.add_enabled(ids, egui::TextEdit::singleline(&mut cred.extra.web_user_element).desired_width(250.0));
        caption(ui, t("Kennwort - ElementID", "Password - element ID"));
        ui.add_enabled(ids, egui::TextEdit::singleline(&mut cred.extra.web_pass_element).desired_width(250.0));
        caption(ui, t("OTP - ElementID", "OTP - element ID"));
        ui.add_enabled(ids, egui::TextEdit::singleline(&mut cred.extra.web_otp_element).desired_width(250.0));
        ui.label(
            RichText::new(t(
                "[UserName], [Password], [OTP] oder leer: das Feld auf der Seite selbst suchen. Eine echte ID nur eintragen, wenn die Suche danebenliegt.",
                "[UserName], [Password], [OTP] or empty: find the field on the page. Enter a real ID only if the search picks the wrong one.",
            ))
            .weak()
            .small(),
        );
        caption(ui, t("Anmeldeknopf - ElementID", "Sign-in button - element ID"));
        ui.add_enabled(ids && cred.extra.web_auto_submit, egui::TextEdit::singleline(&mut cred.extra.web_submit_element).desired_width(250.0).hint_text(t("leer: Enter bzw. Formular abschicken", "empty: Enter or submit the form")));
        caption(ui, t("Auch auf diesen Hosts einfüllen", "Also fill in on these hosts"));
        ui.add_enabled(ids, egui::TextEdit::singleline(&mut cred.extra.web_fill_hosts).desired_width(250.0).hint_text(t("z.B. login.example.com, mehrere mit Komma", "e.g. login.example.com, several with commas")))
            .on_hover_text(t(
                "Beim Laden wird nur auf dem Host der Verbindung eingefüllt, damit die Anmeldedaten nicht auf einer fremden Seite landen. Leitet die Seite zur Anmeldung auf einen anderen Host weiter (etwa Sophos Central auf login.sophos.com), diesen hier eintragen. \"Formularfelder erkennen\" trägt ihn selbst ein.",
                "When loading, filling in only happens on the connection's host so the sign-in data does not end up on a foreign page. If the page redirects to another host for sign-in (e.g. Sophos Central to login.sophos.com), enter it here. \"Detect form fields\" enters it itself.",
            ));
        caption(ui, t("Verzögerung vor dem Einfüllen (ms)", "Delay before filling in (ms)"));
        delay_field(ui, &mut cred.extra.web_fill_delay_ms, ids).on_hover_text(t(
            "Wartezeit nach dem Laden der Seite, bevor Benutzer, Kennwort und OTP eingefüllt und abgeschickt werden. Für Seiten, die ihr Formular erst spät aufbauen.",
            "Wait after the page has loaded before user, password and OTP are filled in and submitted. For pages that build their form late.",
        ));
        if mem_get::<bool>(ui, info_key) {
            web_info_window(ui, info_key);
        }
    });
}

/// Wie viele Angaben unter "Erweitert" von der Vorgabe abweichen.
fn web_changed(x: &crate::model::CredentialExtra) -> usize {
    let own = |v: &str, auto: &str| !v.trim().is_empty() && v != auto;
    [
        x.web_auth_mode != 0,
        own(&x.web_form_element, ""),
        own(&x.web_user_element, WEB_AUTO_USER),
        own(&x.web_pass_element, WEB_AUTO_PASS),
        own(&x.web_otp_element, WEB_AUTO_OTP),
        own(&x.web_submit_element, ""),
        own(&x.web_fill_hosts, ""),
        x.web_fill_delay_ms > 0,
    ]
    .iter()
    .filter(|c| **c)
    .count()
}

fn web_info_window(ui: &mut Ui, key: Id) {
    let ctx = ui.ctx().clone();
    let mut open = true;
    let mut close = false;
    crate::ui_util::titled(&ctx, egui::Window::new(t("Was ist das?", "What is this?"))
        .id(key.with("win"))
        .collapsible(false)
        .resizable(false)
        .default_width(380.0)
        .default_pos(ctx.content_rect().center() - vec2(190.0, 100.0))
        , Glyph::Help, t("Was ist das?", "What is this?"), Some(&mut open), |ui| {
            ui.set_max_width(380.0);
            ui.label(t(
                "Bei formularbasierter Anmeldung füllt Remoteject die Eingabefelder der Anmeldeseite selbst aus. \
                 Felder mit den üblichen Namen (username, password, txt_user, txt_pwd) werden automatisch erkannt.\n\n\
                 Verwendet die Seite andere Felder, hier deren HTML-ID (Attribut id) eintragen, z.B. \"loginUser\" für den Benutzer \
                 und \"loginPass\" für das Kennwort. Die ID findet sich in den Entwicklertools des Browsers (F12) am Eingabefeld.\n\n\
                 Hat die Seite mehrere Formulare, die ID des Anmeldeformulars bei \"Formular\" eintragen (z.B. \"loginform\"): \
                 dann werden die Felder nur darin gesucht und genau dieses Formular abgeschickt.\n\n\
                 Nimmt die Seite Enter nicht an, die ID des Anmeldeknopfs bei \"Anmeldeknopf\" eintragen: \
                 \"Automatisch bestätigen\" klickt dann diesen Knopf.",
                "With form based sign-in Remoteject fills in the input fields of the login page itself. \
                 Fields with the usual names (username, password, txt_user, txt_pwd) are detected automatically.\n\n\
                 If the page uses other fields, enter their HTML ID (attribute id) here, e.g. \"loginUser\" for the user \
                 and \"loginPass\" for the password. The ID can be found with the browser developer tools (F12) on the input field.\n\n\
                 If the page has several forms, enter the ID of the login form under \"Form\" (e.g. \"loginform\"): \
                 the fields are then only searched inside it and exactly this form is submitted.\n\n\
                 If the page ignores Enter, enter the ID of the sign-in button under \"Sign-in button\": \
                 \"Submit automatically\" then clicks this button.",
            ));
            ui.add_space(6.0);
            row_rtl(ui, |ui| {
                if ui_util::icon_button(ui, Glyph::Check, "Ok", true).clicked() {
                    close = true;
                }
            });
        });
    if !open || close {
        mem_set(ui, key, false);
    }
}

/// SSH-Schlüssel: Pfad oder in der Datenbank abgelegt.
fn ssh_key_row(ui: &mut Ui, app: &App, cred: &mut Credential, enabled: bool, id: &str) {
    let err_key = Id::unique((id, "ssh_err"));
    caption(ui, t("SSH Key", "SSH key"));
    ui.horizontal(|ui| {
        let mut mode = cred.extra.ssh_key_embedded;
        if ui_util::combo(ui, (id, "ssh_mode"), 130.0, &mut mode, &[(false, t("Pfad zur Datei", "Path to file").to_string()), (true, t("In Datenbank ablegen", "Store in database").to_string())]) {
            if mode {
                // vorhandene Datei gleich übernehmen
                let path = cred.extra.ssh_key.clone();
                cred.extra.ssh_key_embedded = true;
                if !path.is_empty() && std::path::Path::new(&path).is_file() {
                    if let Err(e) = import_key(cred, &path) {
                        mem_set(ui, err_key, e);
                    }
                } else {
                    cred.extra.ssh_key.clear();
                }
            } else {
                cred.extra.ssh_key_embedded = false;
                cred.extra.ssh_key.clear();
                cred.extra.ssh_key_data.clear();
                cred.extra.ssh_key_ext.clear();
            }
        }
        row_rtl(ui, |ui| {
            if ui_util::icon_button_w(ui, Glyph::Delete, t("Löschen", "Delete"), enabled, 70.0).clicked() {
                cred.extra.ssh_key.clear();
                cred.extra.ssh_key_data.clear();
                cred.extra.ssh_key_ext.clear();
                mem_set(ui, err_key, String::new());
            }
            if ui.add_enabled(enabled, egui::Button::new("...")).on_hover_text(t("Importieren", "Import")).clicked() {
                if let Some(p) = pick_file(&[(t("Schlüsseldateien (*.ppk, *.pem, id_*)", "Key files (*.ppk, *.pem, id_*)"), &["ppk", "pem", "key"]), (t("Alle Dateien (*.*)", "All files (*.*)"), &["*"])]) {
                    if cred.extra.ssh_key_embedded {
                        match import_key(cred, &p) {
                            Ok(()) => mem_set(ui, err_key, String::new()),
                            Err(e) => mem_set(ui, err_key, e),
                        }
                    } else {
                        cred.extra.ssh_key = p;
                    }
                }
            }
            let w = (ui.available_width() - 4.0).max(60.0);
            if cred.extra.ssh_key_embedded {
                let mut shown = if cred.extra.ssh_key_data.is_empty() {
                    String::new()
                } else {
                    let n = crate::app::base64_decode(&cred.extra.ssh_key_data).map(|b| b.len()).unwrap_or(0);
                    format!("{} ({} Bytes)", if cred.extra.ssh_key.is_empty() { cred.extra.ssh_key_ext.as_str() } else { cred.extra.ssh_key.as_str() }, n)
                };
                ui.add_enabled(false, egui::TextEdit::singleline(&mut shown).desired_width(w));
            } else {
                ui.add(egui::TextEdit::singleline(&mut cred.extra.ssh_key).desired_width(w));
            }
        });
    });
    let err: String = mem_get(ui, err_key);
    if !err.is_empty() {
        ui.label(RichText::new(err).color(app.pal.danger));
    }
}

fn import_key(cred: &mut Credential, path: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", t("Datei konnte nicht gelesen werden", "File could not be read")))?;
    let p = std::path::Path::new(path);
    cred.extra.ssh_key_data = crate::app::base64_encode(&bytes);
    cred.extra.ssh_key_ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    cred.extra.ssh_key = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    cred.extra.ssh_key_embedded = true;
    Ok(())
}

// ---------------------------------------------------------------------------
// Farbdialog (Windows-Farbauswahl mit 48 Grundfarben)

pub struct ColorDialog {
    id: String,
    color: Color32,
    /// Farbton, Sättigung, Hellwert (0..1, sRGB) der rechten Seite; hält den Farbton auch bei Grau fest
    hsv: [f32; 3],
    /// Eingabe im Hex-Feld, solange es den Fokus hat
    hex: String,
}

impl ColorDialog {
    pub fn new(id: &str, argb: i64) -> Self {
        let color = ui_util::color_from_argb(argb);
        ColorDialog { id: id.to_string(), color, hsv: rgb_to_hsv(color), hex: hex_of(color) }
    }

    /// `Some(Some(c))` = OK, `Some(None)` = Abbrechen, `None` = noch offen.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<Option<Color32>> {
        let mut result = None;
        let mut open = true;
        crate::ui_util::titled(ctx, egui::Window::new(t("Farbe", "Color"))
            .id(Id::unique(("color_dialog", self.id.as_str())))
            .collapsible(false)
            .resizable(false)
            .default_pos(ctx.content_rect().center() - vec2(140.0, 150.0))
            , Glyph::Palette, t("Farbe", "Color"), Some(&mut open), |ui| {
                ui.horizontal_top(|ui| {
                    let left = ui.vertical(|ui| {
                        ui.label(t("Grundfarben:", "Basic colors:"));
                        let sel_col = ui.visuals().text_color();
                        egui::Grid::new(("color_grid", self.id.as_str())).min_col_width(22.0).spacing([4.0, 4.0]).show(ui, |ui| {
                            for (i, c) in ui_util::BASIC_COLORS.iter().enumerate() {
                                let col = Color32::from_rgb(c[0], c[1], c[2]);
                                let (r, resp) = ui.allocate_exact_size(vec2(22.0, 18.0), Sense::click());
                                ui_util::name_option(&resp, true, col == self.color, &tf("Farbe #{}", "Color #{}", &[&format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2])]));
                                ui.painter().rect_filled(r.shrink(2.0), 0.0, col);
                                ui.painter().rect_stroke(r.shrink(2.0), 0.0, Stroke::new(1.0, Color32::from_gray(128)), StrokeKind::Inside);
                                if col == self.color {
                                    ui.painter().rect_stroke(r, 0.0, Stroke::new(1.5, sel_col), StrokeKind::Inside);
                                }
                                if resp.clicked() {
                                    self.color = col;
                                }
                                if resp.double_clicked() {
                                    result = Some(Some(col));
                                }
                                if i % 8 == 7 {
                                    ui.end_row();
                                }
                            }
                        });
                    });
                    // Trennstrich so hoch wie die höhere Seite, gezeichnet erst danach: ui.separator()
                    // nähme die ganze verfügbare Höhe und zöge das Fenster über den Bildschirm.
                    let (gap, _) = ui.allocate_exact_size(vec2(9.0, 0.0), Sense::hover());
                    let right = ui.vertical(|ui| self.custom_ui(ui));
                    let top = left.response.rect.top();
                    let bottom = left.response.rect.bottom().max(right.response.rect.bottom());
                    ui.painter().vline(gap.center().x, top..=bottom, ui.visuals().widgets.noninteractive.bg_stroke);
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(40.0, 20.0), Sense::hover());
                    ui.painter().rect_filled(r, 0.0, self.color);
                    ui.painter().rect_stroke(r, 0.0, Stroke::new(1.0, Color32::from_gray(128)), StrokeKind::Inside);
                    row_rtl(ui, |ui| {
                        if ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), true).clicked() {
                            result = Some(None);
                        }
                        if ui_util::icon_button(ui, Glyph::Check, "OK", true).clicked() {
                            result = Some(Some(self.color));
                        }
                    });
                });
            });
        if !open {
            return Some(None);
        }
        result
    }

    /// Rechte Seite: Fläche Sättigung/Hellwert, Farbton-Balken, R/G/B und Hex. Eigener Bau statt
    /// egui::color_picker, dessen Zahlenzeile Format-Umschalter und Emoji-Knopf mitbringt.
    fn custom_ui(&mut self, ui: &mut Ui) {
        if hsv_to_rgb(self.hsv) != self.color {
            self.hsv = rgb_to_hsv(self.color);
        }
        let w = 180.0;
        let frame = Stroke::new(1.0, Color32::from_gray(128));

        let (rect, resp) = ui.allocate_exact_size(vec2(w, 126.0), Sense::click_and_drag());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, true, t("Sättigung und Helligkeit, auch über R, G und B darunter", "Saturation and brightness, also via R, G and B below")));
        if let Some(p) = resp.interact_pointer_pos() {
            self.hsv[1] = ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            self.hsv[2] = 1.0 - ((p.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
            self.color = hsv_to_rgb(self.hsv);
        }
        let n = 16u32;
        let mut mesh = egui::Mesh::default();
        for j in 0..=n {
            for i in 0..=n {
                let (s, y) = (i as f32 / n as f32, j as f32 / n as f32);
                mesh.colored_vertex(rect.lerp_inside(vec2(s, y)), hsv_to_rgb([self.hsv[0], s, 1.0 - y]));
            }
        }
        for j in 0..n {
            for i in 0..n {
                let a = j * (n + 1) + i;
                mesh.add_triangle(a, a + 1, a + n + 1);
                mesh.add_triangle(a + 1, a + n + 2, a + n + 1);
            }
        }
        ui.painter().add(egui::Shape::mesh(mesh));
        ui.painter().rect_stroke(rect, 0.0, frame, StrokeKind::Inside);
        let m = rect.lerp_inside(vec2(self.hsv[1], 1.0 - self.hsv[2]));
        let ring = if self.hsv[2] > 0.6 && self.hsv[1] < 0.4 { Color32::BLACK } else { Color32::WHITE };
        ui.painter().circle_stroke(m, 4.0, Stroke::new(1.5, ring));

        ui.add_space(6.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 14.0), Sense::click_and_drag());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, true, t("Farbton", "Hue")));
        if let Some(p) = resp.interact_pointer_pos() {
            self.hsv[0] = ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            self.color = hsv_to_rgb(self.hsv);
        }
        let n = 36u32;
        let mut mesh = egui::Mesh::default();
        for i in 0..=n {
            let h = i as f32 / n as f32;
            let col = hsv_to_rgb([h, 1.0, 1.0]);
            mesh.colored_vertex(rect.lerp_inside(vec2(h, 0.0)), col);
            mesh.colored_vertex(rect.lerp_inside(vec2(h, 1.0)), col);
        }
        for i in 0..n {
            let a = 2 * i;
            mesh.add_triangle(a, a + 1, a + 2);
            mesh.add_triangle(a + 1, a + 3, a + 2);
        }
        ui.painter().add(egui::Shape::mesh(mesh));
        ui.painter().rect_stroke(rect, 0.0, frame, StrokeKind::Inside);
        let x = rect.left() + self.hsv[0] * rect.width();
        let mark = Rect::from_min_max(egui::pos2(x - 2.0, rect.top() - 2.0), egui::pos2(x + 2.0, rect.bottom() + 2.0));
        ui.painter().rect_stroke(mark, 1.0, Stroke::new(1.5, ui.visuals().text_color()), StrokeKind::Middle);

        ui.add_space(8.0);
        let [mut r, mut g, mut b, _] = self.color.to_array();
        let mut changed = false;
        ui.horizontal(|ui| {
            changed |= ui.add(egui::DragValue::new(&mut r).speed(0.5).prefix("R ")).changed();
            changed |= ui.add(egui::DragValue::new(&mut g).speed(0.5).prefix("G ")).changed();
            changed |= ui.add(egui::DragValue::new(&mut b).speed(0.5).prefix("B ")).changed();
        });
        if changed {
            self.color = Color32::from_rgb(r, g, b);
            self.hsv = rgb_to_hsv(self.color);
        }
        ui.horizontal(|ui| {
            ui.label("Hex");
            let resp = ui.add(egui::TextEdit::singleline(&mut self.hex).desired_width(70.0).char_limit(7));
            if resp.changed() {
                if let Some(c) = parse_hex(&self.hex) {
                    self.color = c;
                    self.hsv = rgb_to_hsv(c);
                }
            }
            if !resp.has_focus() {
                self.hex = hex_of(self.color);
            }
        });
    }
}

/// HSV (0..1) nach sRGB, wie der Windows-Farbdialog rechnet (ohne Linearisierung)
fn hsv_to_rgb([h, s, v]: [f32; 3]) -> Color32 {
    let h6 = h.rem_euclid(1.0) * 6.0;
    let i = h6.floor();
    let f = h6 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    let (r, g, b) = match i as i32 % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    let u = |x: f32| (x * 255.0).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(u(r), u(g), u(b))
}

fn rgb_to_hsv(c: Color32) -> [f32; 3] {
    let [r, g, b, _] = c.to_array();
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let d = max - r.min(g).min(b);
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    [h, if max == 0.0 { 0.0 } else { d / max }, max]
}

fn hex_of(c: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b())
}

/// "#RRGGBB" oder "RRGGBB"
fn parse_hex(s: &str) -> Option<Color32> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

// ---------------------------------------------------------------------------
// Schaltfläche mit dem Icon einer Verbindung/eines Ordners

pub fn icon_id_button(ui: &mut Ui, app: &App, icon_id: &str, text: &str) -> egui::Response {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let gw = ui.painter().layout_no_wrap(text.to_string(), font.clone(), Color32::BLACK).size().x;
    let w = (gw + 34.0).max(84.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click());
    ui_util::name_button(&resp, text);
    if ui.is_rect_visible(rect) {
        let vis = ui.style().interact(&resp);
        ui.painter().rect(rect, 2.0, vis.weak_bg_fill, vis.bg_stroke, StrokeKind::Inside);
        let ir = Rect::from_min_size(rect.min + vec2(5.0, 3.0), vec2(16.0, 16.0));
        icons::paint_icon_id(ui, ir, icon_id, &app.icon_tex, app.dark());
        ui.painter().text(egui::pos2(rect.left() + 26.0 + (w - 26.0 - gw) / 2.0 - 2.0, rect.center().y), egui::Align2::LEFT_CENTER, text, font, ui.visuals().text_color());
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// ---------------------------------------------------------------------------
// Zusatzdaten (Name | Wert), letzte leere Zeile zum Hinzufügen

/// `enabled == false` (nur ansehen): Felder aus, keine Zeile zum Hinzufügen; die Liste scrollt
/// trotzdem (in einem gesperrten Ui scrollt egui nicht, deshalb wird erst darin gesperrt).
pub fn extra_grid(ui: &mut Ui, app: &App, rows: &mut Vec<NameValue>, id: &str, enabled: bool) {
    let pal = &app.pal;
    let total = ui.available_width();
    let wd = ui_util::col_widths(total - 26.0, &[1.0, 2.0]);
    ui_util::grid_header(ui, pal, &[(t("Name", "Name"), wd[0]), (t("Wert", "Value"), wd[1])]);
    let mut del: Option<usize> = None;
    let h = (ui.available_height() - 4.0).max(80.0);
    egui::ScrollArea::vertical().id_salt((id, "extra_scroll")).max_height(h).auto_shrink([false, true]).show(ui, |ui| {
        if !enabled {
            ui.disable();
        }
        let n = rows.len();
        for i in 0..n + enabled as usize {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let marker = if i == n { "*" } else { "" };
                ui.add_sized([18.0, 20.0], egui::Label::new(RichText::new(marker).weak()));
                if i < n {
                    let r = &mut rows[i];
                    ui.add(egui::TextEdit::singleline(&mut r.name).id(Id::unique((id, "x", i, 0))).desired_width(wd[0] - 4.0));
                    ui.add(egui::TextEdit::singleline(&mut r.value).id(Id::unique((id, "x", i, 1))).desired_width(wd[1] - 4.0));
                    if ui_util::tool_button(ui, Glyph::Delete, "", false).on_hover_text(t("Zeile löschen", "Delete row")).clicked() {
                        del = Some(i);
                    }
                } else {
                    let mut name = String::new();
                    let mut value = String::new();
                    ui.add(egui::TextEdit::singleline(&mut name).id(Id::unique((id, "x", i, 0))).desired_width(wd[0] - 4.0));
                    ui.add(egui::TextEdit::singleline(&mut value).id(Id::unique((id, "x", i, 1))).desired_width(wd[1] - 4.0));
                    if !name.is_empty() || !value.is_empty() {
                        rows.push(NameValue { name, value });
                    }
                }
            });
        }
    });
    if let Some(i) = del {
        rows.remove(i);
    }
}

/// Leere Zeilen vor dem Speichern entfernen.
pub fn clean_extra(rows: &[NameValue]) -> Vec<NameValue> {
    rows.iter()
        .filter(|r| !r.name.trim().is_empty() || !r.value.trim().is_empty())
        .map(|r| NameValue { name: r.name.trim().to_string(), value: r.value.clone() })
        .collect()
}

// ---------------------------------------------------------------------------
// Programme vor/nach der Verbindung: Auswahl + Hinzufügen + Löschen + Liste

/// `enabled == false` (nur ansehen): Auswahl und Knöpfe aus, die Liste scrollt trotzdem. `from`:
/// Ordner, von dem geerbt wird; dessen Programme stehen ausgegraut voran, so laufen sie auch.
#[allow(clippy::too_many_arguments)]
pub fn apps_list(ui: &mut Ui, app: &App, list: &mut Vec<i64>, id: &str, height: f32, enabled: bool, from: Option<&str>, before: bool) {
    let name_of = |id: i64| app.app_by_id(id).map(|a| a.name.clone()).unwrap_or_else(|| format!("#{id}"));
    let inherited: Vec<(String, String)> = from.map(|p| app.inherited_apps(p, before)).unwrap_or_default().into_iter().map(|(id, f)| (name_of(id), app.place_path(&f.id).join(" > "))).collect();
    let combo_key = Id::unique((id, "apps_combo"));
    let row_key = Id::unique((id, "apps_row"));
    let mut pick: Option<i64> = mem_get(ui, combo_key);
    let mut row: Option<usize> = mem_get(ui, row_key);
    if pick.is_none() {
        pick = app.apps.first().map(|a| a.id);
    }
    ui.add_enabled_ui(enabled, |ui| row_rtl(ui, |ui| {
        if ui_util::icon_button(ui, Glyph::Remove, t("Löschen", "Delete"), row.is_some()).clicked() {
            if let Some(r) = row {
                if r < list.len() {
                    list.remove(r);
                }
                row = None;
            }
        }
        if ui_util::icon_button(ui, Glyph::Add, t("Hinzufügen", "Add"), pick.is_some()).clicked() {
            if let Some(p) = pick {
                if !list.contains(&p) {
                    list.push(p);
                }
            }
        }
        let opts: Vec<(Option<i64>, String)> = app.apps.iter().map(|a| (Some(a.id), a.name.clone())).collect();
        let w = (ui.available_width() - 4.0).max(100.0);
        ui_util::combo(ui, (id, "apps_cb"), w, &mut pick, &opts);
    }));
    ui.add_space(2.0);
    // Spalte zur Herkunft nur, wenn es etwas zu zeigen gibt
    let parts: &[f32] = if inherited.is_empty() { &[1.0] } else { &[1.0, 1.2] };
    let wd = ui_util::col_widths(ui.available_width(), parts);
    let heads: Vec<(&str, f32)> = [t("Name", "Name"), t("Geerbt von", "Inherited from")].into_iter().zip(wd.iter().copied()).collect();
    ui_util::grid_header(ui, &app.pal, &heads);
    egui::ScrollArea::vertical().id_salt((id, "apps_scroll")).max_height(height).auto_shrink([false, false]).show(ui, |ui| {
        if !enabled {
            ui.disable();
        }
        for (name, place) in &inherited {
            inherited_row(ui, app, &[(name.clone(), wd[0]), (place.clone(), wd[1])]);
        }
        for (i, aid) in list.iter().enumerate() {
            let cells: Vec<(String, f32)> = [name_of(*aid), String::new()].into_iter().zip(wd.iter().copied()).collect();
            if ui_util::grid_row(ui, &app.pal, row == Some(i), &cells, &[]).clicked() {
                row = Some(i);
            }
        }
    });
    mem_set(ui, combo_key, pick);
    mem_set(ui, row_key, row);
}

// ---------------------------------------------------------------------------
// Beschreibung mit einfacher Formatierung (fett, kursiv, unterstrichen, Farbe)
//
// Klartext steht in `description`, die Formatierung als kleine Auszeichnung in
// `description_ex`: [b]..[/b], [i]..[/i], [u]..[/u], [color=#rrggbb]..[/color], "[[" = "[".

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct CharStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub color: Option<[u8; 3]>,
}

pub struct DescEditor {
    pub text: String,
    styles: Vec<CharStyle>,
    prev: String,
    typing: Option<CharStyle>,
    last_cursor: Option<(usize, usize)>,
    color: [u8; 3],
    id: Id,
}

impl DescEditor {
    pub fn new(id: &str, plain: &str, markup: &str) -> Self {
        let (text, styles) = if markup.is_empty() {
            (plain.to_string(), vec![CharStyle::default(); plain.chars().count()])
        } else {
            let (t2, s2) = parse_markup(markup);
            if plain.is_empty() || t2 == plain {
                (t2, s2)
            } else {
                // Klartext wurde anderswo geändert: der gewinnt
                (plain.to_string(), vec![CharStyle::default(); plain.chars().count()])
            }
        };
        DescEditor { prev: text.clone(), text, styles, typing: None, last_cursor: None, color: [192, 0, 0], id: Id::unique(("desc_editor", id)) }
    }

    pub fn plain(&self) -> String {
        self.text.clone()
    }

    pub fn markup(&self) -> String {
        let styles = adjust_styles(&self.prev, &self.styles, &self.text, self.typing);
        if styles.iter().all(|s| *s == CharStyle::default()) {
            return String::new();
        }
        to_markup(&self.text, &styles)
    }

    /// Text oder Formatierung anders als gespeichert? Eine nur anders geschriebene Auszeichnung zählt
    /// nicht.
    pub fn changed_from(&self, plain: &str, markup: &str) -> bool {
        self.plain() != plain || self.markup() != DescEditor::new("", plain, markup).markup()
    }

    fn selection(&self, ctx: &egui::Context) -> Option<(usize, usize)> {
        egui::TextEdit::load_state(ctx, self.id).and_then(|s| s.cursor.char_range()).map(|r| {
            let a = r.primary.index.0;
            let b = r.secondary.index.0;
            (a.min(b), a.max(b))
        })
    }

    fn style_at(&self, sel: Option<(usize, usize)>) -> CharStyle {
        if let Some(ty) = self.typing {
            return ty;
        }
        match sel {
            Some((a, b)) if a < b => self.styles.get(a).copied().unwrap_or_default(),
            Some((a, _)) if a > 0 => self.styles.get(a - 1).copied().unwrap_or_default(),
            _ => self.styles.first().copied().unwrap_or_default(),
        }
    }

    fn apply(&mut self, sel: Option<(usize, usize)>, f: impl Fn(&mut CharStyle)) {
        match sel {
            Some((a, b)) if a < b => {
                let b = b.min(self.styles.len());
                for s in &mut self.styles[a.min(b)..b] {
                    f(s);
                }
            }
            _ => {
                let mut st = self.style_at(sel);
                f(&mut st);
                self.typing = Some(st);
            }
        }
    }

    /// `enabled == false` (nur ansehen): Werkzeugleiste und Text aus, der Text scrollt trotzdem.
    pub fn ui(&mut self, ui: &mut Ui, enabled: bool) {
        let ctx = ui.ctx().clone();
        let sel = self.selection(&ctx);
        let cur = self.style_at(sel);
        let mut refocus = false;
        let bar = ui.visuals().faint_bg_color;
        egui::Frame::new().fill(bar).inner_margin(egui::Margin::same(2)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !enabled {
                ui.disable();
            }
            ui.horizontal(|ui| {
                if ui_util::tool_button(ui, Glyph::Bold, "", cur.bold).on_hover_text(t("Fett", "Bold")).clicked() {
                    let v = !cur.bold;
                    self.apply(sel, |s| s.bold = v);
                    refocus = true;
                }
                if ui_util::tool_button(ui, Glyph::Italic, "", cur.italic).on_hover_text(t("Kursiv", "Italic")).clicked() {
                    let v = !cur.italic;
                    self.apply(sel, |s| s.italic = v);
                    refocus = true;
                }
                if ui_util::tool_button(ui, Glyph::Underline, "", cur.underline).on_hover_text(t("Unterstrichen", "Underline")).clicked() {
                    let v = !cur.underline;
                    self.apply(sel, |s| s.underline = v);
                    refocus = true;
                }
                ui.separator();
                if ui_util::tool_button(ui, Glyph::Palette, "", cur.color.is_some()).on_hover_text(t("Textfarbe anwenden", "Apply text color")).clicked() {
                    let c = self.color;
                    self.apply(sel, |s| s.color = Some(c));
                    refocus = true;
                }
                if egui::color_picker::color_edit_button_srgb(ui, &mut self.color).on_hover_text(t("Textfarbe wählen", "Choose text color")).changed() {
                    let c = self.color;
                    self.apply(sel, |s| s.color = Some(c));
                }
                if ui_util::tool_button(ui, Glyph::Clear, "", false).on_hover_text(t("Formatierung entfernen", "Clear formatting")).clicked() {
                    self.apply(sel, |s| *s = CharStyle::default());
                    refocus = true;
                }
            });
        });
        if refocus {
            ctx.memory_mut(|m| m.request_focus(self.id));
        }
        // Editor mit formatierter Darstellung
        let font = egui::TextStyle::Body.resolve(ui.style());
        let text_col = ui.visuals().text_color();
        let prev = &self.prev;
        let styles = &self.styles;
        let typing = self.typing;
        let mut layouter = |ui: &Ui, buf: &dyn TextBuffer, wrap: f32| {
            let st = adjust_styles(prev, styles, buf.as_str(), typing);
            let mut job = build_job(buf.as_str(), &st, &font, text_col);
            job.wrap.max_width = wrap;
            ui.painter().layout_job(job)
        };
        let size = vec2(ui.available_width(), (ui.available_height() - 4.0).max(120.0));
        egui::ScrollArea::vertical().id_salt(self.id.with("scroll")).max_height(size.y).auto_shrink([false, false]).show(ui, |ui| {
            if !enabled {
                ui.disable();
            }
            ui.add_sized(size, egui::TextEdit::multiline(&mut self.text).id(self.id).desired_width(f32::INFINITY).layouter(&mut layouter));
        });
        let sel_now = self.selection(&ctx);
        if self.text != self.prev {
            self.styles = adjust_styles(&self.prev, &self.styles, &self.text, self.typing);
            self.prev = self.text.clone();
        } else if sel_now != self.last_cursor && !refocus {
            // Cursor bewegt, ohne zu tippen: Tippformat verwerfen
            if self.last_cursor.is_some() {
                self.typing = None;
            }
        }
        self.last_cursor = sel_now;
    }
}

/// Formatierung an geänderten Text anpassen (gemeinsamer Anfang/Ende bleibt, Neues erbt).
fn adjust_styles(prev: &str, styles: &[CharStyle], new: &str, typing: Option<CharStyle>) -> Vec<CharStyle> {
    if prev == new && styles.len() == new.chars().count() {
        return styles.to_vec();
    }
    let a: Vec<char> = prev.chars().collect();
    let b: Vec<char> = new.chars().collect();
    let mut p = 0;
    while p < a.len() && p < b.len() && a[p] == b[p] {
        p += 1;
    }
    let mut s = 0;
    while s < a.len() - p && s < b.len() - p && a[a.len() - 1 - s] == b[b.len() - 1 - s] {
        s += 1;
    }
    let get = |i: usize| styles.get(i).copied().unwrap_or_default();
    let fill = typing.unwrap_or_else(|| if p > 0 { get(p - 1) } else { get(0) });
    let mut out = Vec::with_capacity(b.len());
    for i in 0..p {
        out.push(get(i));
    }
    for _ in p..(b.len() - s) {
        out.push(fill);
    }
    for i in (a.len() - s)..a.len() {
        out.push(get(i));
    }
    out
}

fn build_job(text: &str, styles: &[CharStyle], font: &egui::FontId, text_col: Color32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let st = styles.get(i).copied().unwrap_or_default();
        let mut j = i + 1;
        while j < chars.len() && styles.get(j).copied().unwrap_or_default() == st {
            j += 1;
        }
        let run: String = chars[i..j].iter().collect();
        let color = st.color.map(|c| Color32::from_rgb(c[0], c[1], c[2])).unwrap_or(text_col);
        let font_id = if st.bold { crate::theme::bold(font.size) } else { font.clone() };
        let fmt = egui::text::TextFormat {
            font_id,
            color,
            italics: st.italic,
            underline: if st.underline { Stroke::new(1.0, color) } else { Stroke::NONE },
            ..Default::default()
        };
        job.append(&run, 0.0, fmt);
        i = j;
    }
    if chars.is_empty() {
        job.append("", 0.0, egui::text::TextFormat { font_id: font.clone(), color: text_col, ..Default::default() });
    }
    job
}

fn open_tags(out: &mut String, s: &CharStyle) {
    if let Some(c) = s.color {
        out.push_str(&format!("[color=#{:02x}{:02x}{:02x}]", c[0], c[1], c[2]));
    }
    if s.bold {
        out.push_str("[b]");
    }
    if s.italic {
        out.push_str("[i]");
    }
    if s.underline {
        out.push_str("[u]");
    }
}

fn close_tags(out: &mut String, s: &CharStyle) {
    if s.underline {
        out.push_str("[/u]");
    }
    if s.italic {
        out.push_str("[/i]");
    }
    if s.bold {
        out.push_str("[/b]");
    }
    if s.color.is_some() {
        out.push_str("[/color]");
    }
}

fn to_markup(text: &str, styles: &[CharStyle]) -> String {
    let mut out = String::new();
    let mut cur = CharStyle::default();
    for (i, ch) in text.chars().enumerate() {
        let st = styles.get(i).copied().unwrap_or_default();
        if st != cur {
            close_tags(&mut out, &cur);
            open_tags(&mut out, &st);
            cur = st;
        }
        if ch == '[' {
            out.push_str("[[");
        } else {
            out.push(ch);
        }
    }
    close_tags(&mut out, &cur);
    out
}

fn parse_markup(s: &str) -> (String, Vec<CharStyle>) {
    let chars: Vec<char> = s.chars().collect();
    let mut text = String::new();
    let mut styles = Vec::new();
    let mut st = CharStyle::default();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '[' {
            if chars.get(i + 1) == Some(&'[') {
                text.push('[');
                styles.push(st);
                i += 2;
                continue;
            }
            if let Some(end) = chars[i + 1..].iter().position(|x| *x == ']') {
                let tag: String = chars[i + 1..i + 1 + end].iter().collect();
                let tl = tag.to_ascii_lowercase();
                let known = match tl.as_str() {
                    "b" => {
                        st.bold = true;
                        true
                    }
                    "/b" => {
                        st.bold = false;
                        true
                    }
                    "i" => {
                        st.italic = true;
                        true
                    }
                    "/i" => {
                        st.italic = false;
                        true
                    }
                    "u" => {
                        st.underline = true;
                        true
                    }
                    "/u" => {
                        st.underline = false;
                        true
                    }
                    "/color" => {
                        st.color = None;
                        true
                    }
                    x if x.starts_with("color=#") && x.len() == 13 => {
                        let h = &x[7..];
                        let p = |k: usize| u8::from_str_radix(h.get(k..k + 2)?, 16).ok();
                        if let (Some(r), Some(g), Some(b)) = (p(0), p(2), p(4)) {
                            st.color = Some([r, g, b]);
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if known {
                    i += end + 2;
                    continue;
                }
            }
        }
        text.push(c);
        styles.push(st);
        i += 1;
    }
    (text, styles)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vorn fällt weg, was nicht passt, der Zielordner bleibt.
    #[test]
    fn short_path_keeps_the_end() {
        let p: Vec<String> = ["Verbindungen", "Kunden", "Nord", "Server"].map(String::from).to_vec();
        let w = |s: &str| s.chars().count() as f32;
        assert_eq!(short_path(&p, 100.0, w), "Verbindungen > Kunden > Nord > Server");
        assert_eq!(short_path(&p, 30.0, w), "... > Kunden > Nord > Server");
        assert_eq!(short_path(&p, 13.0, w), "... > Server");
        assert_eq!(short_path(&p, 3.0, w), "Server");
        assert_eq!(short_path(&p[..1], 3.0, w), "Verbindungen");
    }

    /// Knoten (Beschriftung, oberer Rand) eines Bilds von `add`, über accesskit
    fn labels(add: impl FnMut(&mut Ui)) -> Vec<(String, f64, bool)> {
        let mut add = add;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| add(ui));
        out.textures_delta.clear();
        let upd = out.platform_output.accesskit_update.expect("accesskit");
        upd.nodes
            .iter()
            .filter_map(|(_, n)| Some((n.label().or_else(|| n.value())?.to_string(), n.bounds().map(|b| b.y0).unwrap_or(-1.0), n.is_disabled())))
            .collect()
    }

    fn find<'a>(nodes: &'a [(String, f64, bool)], de: &str, en: &str) -> Option<&'a (String, f64, bool)> {
        nodes.iter().find(|(l, _, _)| l == de || l == en)
    }

    /// Ist der Haken "Dynamische Auflösung" im Reiter Standard gesperrt?
    fn dynamic_disabled(app: &App, s: &mut RdpSettings) -> Option<bool> {
        let nodes = labels(|ui| super::rdp_standard(ui, app, s, true, "t"));
        find(&nodes, "Dynamische Auflösung", "Dynamic resolution").map(|n| n.2)
    }

    #[test]
    fn dynamic_checkbox_greyed_where_it_has_no_effect() {
        let (_g, app) = crate::testutil::demo_app("dynres", None);
        let mut s = RdpSettings { dynamic_resolution: true, display: RdpDisplay::TabKeepResolution, ..Default::default() };
        assert_eq!(dynamic_disabled(&app, &mut s), Some(true), "Tab (Auflösung beachten)");
        s.display = RdpDisplay::Tab;
        assert_eq!(dynamic_disabled(&app, &mut s), Some(false), "Tab");
        s.display = RdpDisplay::Window;
        assert_eq!(dynamic_disabled(&app, &mut s), Some(false), "Fenster");
        s.display = RdpDisplay::FullscreenMulti;
        assert_eq!(dynamic_disabled(&app, &mut s), Some(false), "Mehrere Monitore (mstsc)");
        assert!(s.dynamic_resolution, "Ausgrauen ändert den Haken nicht");
    }

    /// Der Haken "Mehrere Monitore verwenden" ist weg (das ist jetzt eine Art), "Dynamische
    /// Auflösung" steht auf Standard unter der Auflösung und über "Fensterinhalt beim Ziehen
    /// anzeigen", der Reiter Verbindung hat beides nicht.
    #[test]
    fn multimon_is_a_type_and_dynamic_on_standard() {
        let (_g, app) = crate::testutil::demo_app("multimon-ui", None);
        let mut s = RdpSettings { display: RdpDisplay::Tab, ..Default::default() };
        let multimon = ("Mehrere Monitore verwenden", "Use multiple monitors");
        let std = labels(|ui| super::rdp_standard(ui, &app, &mut s, true, "t"));
        assert!(find(&std, multimon.0, multimon.1).is_none(), "Standard ohne Haken");
        let dynamic = find(&std, "Dynamische Auflösung", "Dynamic resolution").expect("Dynamische Auflösung auf Standard").1;
        let res = find(&std, "Auflösung", "Resolution").expect("Auflösung").1;
        let drag = find(&std, "Fensterinhalt beim Ziehen anzeigen", "Show window contents while dragging").expect("Fensterinhalt").1;
        assert!(res < dynamic && dynamic < drag, "Auflösung {res}, Dynamisch {dynamic}, Ziehen {drag}");
        let conn = labels(|ui| super::rdp_connection(ui, &app, &mut s));
        assert!(find(&conn, multimon.0, multimon.1).is_none(), "Verbindung ohne Haken");
        assert!(find(&conn, "Dynamische Auflösung", "Dynamic resolution").is_none(), "Verbindung ohne Dynamische Auflösung");
        // Persönlicher Fensterblock ebenso ohne Haken
        let mut st = (crate::dialogs::rdp_personal_ui::BlockState::Own, crate::rdp_personal::WindowVals::from_settings(&s));
        let mut look = (crate::dialogs::rdp_personal_ui::BlockState::Connection, crate::rdp_personal::LookVals::default());
        let mut sound = (crate::dialogs::rdp_personal_ui::BlockState::Connection, crate::rdp_personal::SoundVals::default());
        let pers = labels(|ui| crate::dialogs::rdp_personal_ui::block_editor(ui, &app, "t", false, &mut st, &mut look, &mut sound, true));
        assert!(find(&pers, multimon.0, multimon.1).is_none(), "persönlicher Block ohne Haken");
        assert!(find(&pers, "Dynamische Auflösung", "Dynamic resolution").is_some());
    }

    /// Reiter Verbindung: die vier Haken, die früher für alle RDP-Verbindungen gemeinsam galten.
    /// Ansehen allein legt nichts fest.
    #[test]
    fn connection_tab_has_former_shared_options() {
        let (_g, app) = crate::testutil::demo_app("conn-tab", None);
        let mut s = RdpSettings::default();
        let nodes = labels(|ui| super::rdp_connection(ui, &app, &mut s));
        for (de, en) in [
            ("Automatisch neu verbinden", "Reconnect automatically"),
            ("Hohe DPI an den Server weitergeben", "Pass high DPI on to the server"),
            ("Beim Trennen Benutzer abmelden", "Log off user on disconnect"),
            ("Über Tastatureingabe abmelden", "Log off via keyboard input"),
        ] {
            assert!(find(&nodes, de, en).is_some(), "{de}");
        }
        assert_eq!(s, RdpSettings::default());
    }

    /// Die Art bietet beide Vollbild-Arten für mehrere Monitore an, mit den neuen Texten
    #[test]
    fn display_types_for_multiple_monitors() {
        assert!(RdpDisplay::ALL.contains(&RdpDisplay::FullscreenMulti) && RdpDisplay::ALL.contains(&RdpDisplay::FullscreenAll));
        let names: Vec<String> = RdpDisplay::ALL.iter().map(|d| crate::i18n::tk(d.key()).to_string()).collect();
        for (de, en) in [("Vollbild (Mehrere Monitore)", "Full screen (multiple monitors)"), ("Vollbild (Über alle Monitore gespannt)", "Full screen (spanned across all monitors)")] {
            assert!(names.iter().any(|n| n == de || n == en), "{de} fehlt in {names:?}");
        }
        assert!(!crate::rdp_ax::uses_activex(&RdpSettings { display: RdpDisplay::FullscreenMulti, ..Default::default() }), "über mstsc");
    }

    #[test]
    fn delay_text() {
        assert_eq!(parse_delay(""), 0, "leer = keine Verzögerung");
        assert_eq!(parse_delay("1500"), 1500);
        assert_eq!(parse_delay(" 2 000 ms"), 2000);
        assert_eq!(parse_delay("999999"), 60_000);
    }

    #[test]
    fn hsv_roundtrip_for_basic_colors() {
        for c in ui_util::BASIC_COLORS.iter() {
            let col = Color32::from_rgb(c[0], c[1], c[2]);
            assert_eq!(hsv_to_rgb(rgb_to_hsv(col)), col, "{}", hex_of(col));
        }
    }

    #[test]
    fn hex_field() {
        assert_eq!(parse_hex("#0080FF"), Some(Color32::from_rgb(0, 0x80, 0xff)));
        assert_eq!(parse_hex("ff8040"), Some(Color32::from_rgb(0xff, 0x80, 0x40)));
        assert_eq!(parse_hex("#0080F"), None);
        assert_eq!(parse_hex("#00G0FF"), None);
        assert_eq!(hex_of(Color32::from_rgb(1, 0xab, 0xff)), "#01ABFF");
    }

    /// Farbangabe mit Umlaut (Import, fremder Eintrag): bleibt Text, kein Absturz.
    #[test]
    fn markup_with_broken_color() {
        for m in ["[color=#aäbbb]x", "[color=#ääü]x", "[color=#12345]x"] {
            assert_eq!(parse_markup(m).0, m);
        }
    }

    #[test]
    fn markup_roundtrip() {
        let text = "Hallo [Welt] fett";
        let mut st = vec![CharStyle::default(); text.chars().count()];
        st[0].bold = true;
        st[1].bold = true;
        st[13].color = Some([255, 0, 0]);
        st[14].italic = true;
        let m = to_markup(text, &st);
        let (t2, s2) = parse_markup(&m);
        assert_eq!(t2, text);
        assert_eq!(s2, st);
    }

    #[test]
    fn adjust_insert() {
        let st = vec![CharStyle { bold: true, ..Default::default() }; 3];
        let r = adjust_styles("abc", &st, "abXc", None);
        assert_eq!(r.len(), 4);
        assert!(r[2].bold);
    }

    /// Bei Eingebaut sind PuTTY-Dinge gesperrt (Port nicht), bei PuTTY nur die Mitschrift.
    #[test]
    fn terminal_choice_greys_putty_only() {
        let cmd = ("Eigene Commandline verwenden", "Use own command line");
        let log = ("Mitschrift schreiben", "Write transcript");
        let mut s = PuttySettings { builtin: Some(true), ..Default::default() };
        let n = labels(|ui| super::putty_settings(ui, &mut s, true, "t"));
        assert!(find(&n, cmd.0, cmd.1).expect("Befehlszeile").2, "Eingebaut: Befehlszeile gesperrt");
        assert!(!find(&n, "Port", "Port").expect("Port").2, "Eingebaut: Port frei");
        assert!(!find(&n, log.0, log.1).expect("Mitschrift").2, "Eingebaut: Mitschrift frei");
        let mut s = PuttySettings { builtin: Some(false), ..Default::default() };
        let n = labels(|ui| super::putty_settings(ui, &mut s, true, "t"));
        assert!(find(&n, log.0, log.1).expect("Mitschrift").2, "PuTTY: Mitschrift gesperrt");
        assert!(!find(&n, cmd.0, cmd.1).expect("Befehlszeile").2, "PuTTY: Befehlszeile frei");
        assert!(!find(&n, "Port", "Port").expect("Port").2, "PuTTY: Port frei");
        assert_eq!(s.builtin, Some(false), "Anzeigen ändert nichts");
    }

    /// Aussehen: Fett, Qualität und Mauszeiger liest nur PuTTY, Cursor blinken das Terminal.
    #[test]
    fn look_page_greys_what_builtin_ignores() {
        let mut s = PuttySettings::default();
        for (builtin, grey) in [(true, true), (false, false)] {
            let n = labels(|ui| super::putty_look(ui, &mut s, "t", builtin));
            for (de, en) in [("Qualität", "Quality"), ("Fett", "Bold"), ("Mauszeiger beim Tippen ausblenden", "Hide mouse pointer when typing")] {
                assert_eq!(find(&n, de, en).expect(de).2, grey, "{de}, eingebaut: {builtin}");
            }
            assert!(!find(&n, "Cursor blinken", "Cursor blinks").expect("Cursor blinken").2, "Cursor blinken bleibt frei");
            assert!(!find(&n, "Schriftart", "Font").expect("Schriftart").2);
        }
    }

    /// Alte Einstellungen mit PuTTY-Eigenheit ohne Wahl: die Auswahl steht auf PuTTY, mit Grund.
    #[test]
    fn old_putty_only_settings_show_putty_and_reason() {
        let mut s = PuttySettings { own_cmdline: true, cmdline: "-ssh".into(), ..Default::default() };
        assert!(s.builtin.is_none());
        let n = labels(|ui| super::putty_settings(ui, &mut s, true, "t"));
        assert!(find(&n, "PuTTY", "PuTTY").is_some(), "Auswahl zeigt PuTTY: {n:?}");
        assert!(find(&n, "Eingebaut", "Built-in").is_none(), "nicht Eingebaut");
        let reason = s.putty_only().expect("Grund");
        assert!(n.iter().any(|(l, _, _)| l.contains(reason)), "Grund steht da: {n:?}");
        assert!(s.builtin.is_none(), "Anzeigen legt nichts fest");
        // Ohne PuTTY-Eigenheit: Eingebaut, kein Grund
        let mut s = PuttySettings::default();
        let n = labels(|ui| super::putty_settings(ui, &mut s, true, "t"));
        assert!(find(&n, "Eingebaut", "Built-in").is_some());
    }
}
