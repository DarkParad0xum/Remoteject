//! Persönlicher Bereich in der Oberfläche: Menü Sicherheit (anlegen, wiederherstellen, verwerfen,
//! neuer Wiederherstellungscode), die Meldung bei der Anmeldung und die Dialoge dazu.
//! Die Arbeit macht `FileOps` (`dbfile/personal.rs`); der
//! Wiederherstellungscode steht nur im Dialog, der ihn einmal zeigt, nirgends sonst (auch nicht
//! im Logbuch).

use crate::app::{App, DialogView, Node};
use crate::dbfile::personal::PersonalState;
use crate::fault::Fault;
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use egui::{vec2, RichText};

/// Ziel der Meldungen im Logbuch
const LOG_TARGET: &str = "Remoteject.Account.Personal";

pub fn label_create() -> &'static str {
    t("Persönlichen Bereich anlegen", "Create personal area")
}

pub fn label_restore() -> &'static str {
    t("Persönlichen Bereich wiederherstellen…", "Restore personal area…")
}

pub fn label_discard() -> &'static str {
    t("Gesperrten Bereich verwerfen…", "Discard locked area…")
}

pub fn label_new_code() -> &'static str {
    t("Neuen Wiederherstellungscode erzeugen…", "Create new recovery code…")
}

pub fn code_saved() -> &'static str {
    t("Ich habe den Code gesichert", "I have saved the code")
}

pub fn renew_warning() -> &'static str {
    t(
        "Der bisherige Code öffnet danach nur noch ältere Kopien der Datei, und darin nichts, was später dazukommt.",
        "Afterwards the previous code only opens older copies of the file, and nothing added later.",
    )
}

pub fn restore_button() -> &'static str {
    t("Wiederherstellen", "Restore")
}

pub fn via_code() -> &'static str {
    t("Mit Wiederherstellungscode", "With recovery code")
}

pub fn via_keyfile() -> &'static str {
    t("Mit Schlüsseldatei", "With key file")
}

pub fn nothing_left() -> &'static str {
    t(
        "Für diesen Bereich gibt es weder Schlüsseldatei noch Wiederherstellungscode. Niemand kann ihn wieder öffnen, auch kein Administrator.",
        "There is neither a key file nor a recovery code for this area. Nobody can open it again, not even an administrator.",
    )
}

pub fn discard_button() -> &'static str {
    t("Bereich verwerfen…", "Discard area…")
}

pub fn discard_loss() -> &'static str {
    t(
        "Der gesperrte Bereich wird samt allen Ordnern, Verbindungen, Anmeldedaten und Einstellungen darin endgültig gelöscht. Das lässt sich nicht rückgängig machen.",
        "The locked area is deleted permanently, with all folders, connections, credentials and settings in it. This cannot be undone.",
    )
}

pub fn discard_final() -> &'static str {
    t("Endgültig verwerfen", "Discard permanently")
}

/// Meldung bei der Anmeldung mit gesperrtem Bereich (Logbuch und Statuszeile).
pub fn locked_note(recoverable: bool) -> String {
    if recoverable {
        tf(
            "Dein persönlicher Bereich ist gesperrt (etwa nach einem Kennwort-Reset). Wiederherstellen unter Sicherheit > {}, mit Wiederherstellungscode oder Schlüsseldatei.",
            "Your personal area is locked (for example after a password reset). Restore it under Security > {}, with your recovery code or key file.",
            &[label_restore()],
        )
    } else {
        tf(
            "Dein persönlicher Bereich ist gesperrt und lässt sich nicht wiederherstellen. Unter Sicherheit > {} kannst du ihn verwerfen und danach einen neuen anlegen.",
            "Your personal area is locked and cannot be restored. Under Security > {} you can discard it and then create a new one.",
            &[label_discard()],
        )
    }
}

/// Offline (Cache-Kopie nur lesend): am Bereich lässt sich nichts ändern.
fn offline(app: &App) -> bool {
    app.db.remote().is_some_and(|r| r.offline())
}

fn offline_text() -> String {
    t("Ohne Verbindung zum Server geht das nicht.", "Not possible without a connection to the server.").into()
}

/// Einträge des Menüs Konten zum persönlichen Bereich, je Grund für ausgegraut (`None`:
/// bedienbar).
pub struct AreaMenu {
    /// "Persönlichen Bereich anlegen", immer da
    pub create: Option<String>,
    /// Gesperrter Bereich, der sich wiederherstellen lässt: "wiederherstellen…"
    pub restore: Option<Option<String>>,
    /// Gesperrter Bereich ohne jeden Weg zurück: "verwerfen…"
    pub discard: Option<Option<String>>,
    /// Offener Bereich: "Neuen Wiederherstellungscode erzeugen…"
    pub new_code: Option<Option<String>>,
}

/// Was das Menü Sicherheit zum Bereich anbietet, nach dem Stand der Datei.
pub fn area_menu(app: &App) -> AreaMenu {
    let Some(ops) = app.db.file() else { return AreaMenu { create: Some(String::new()), restore: None, discard: None, new_code: None } };
    let own = if offline(app) {
        Some(offline_text())
    } else if !ops.own_key() {
        Some(crate::dbfile::personal::need_own_key().text)
    } else {
        None
    };
    match ops.personal_state() {
        PersonalState::None => AreaMenu { create: own, restore: None, discard: None, new_code: None },
        PersonalState::Open(_) => AreaMenu { create: Some(crate::dbfile::personal::already()), restore: None, discard: None, new_code: Some(own) },
        PersonalState::Locked { recoverable, .. } => AreaMenu {
            create: Some(crate::dbfile::personal::locked(recoverable)),
            restore: recoverable.then(|| own.clone()),
            discard: (!recoverable).then_some(own),
            new_code: None,
        },
    }
}

/// Beschriftung des Schlüssel-Abschnitts im Menü Sicherheit (neuer Wiederherstellungscode) für
/// Screenreader bei geschlossenem Menü. Jedes Bild: nur nach dem Stand von
/// `reload_all` (offener Bereich), ohne die Datei zu lesen; einen gesperrten Bereich nennt erst
/// das geöffnete Menü.
pub fn key_labels(app: &App) -> Vec<&'static str> {
    if app.personal.is_some() {
        vec![label_new_code()]
    } else {
        Vec::new()
    }
}

/// Bereich im Baum aufklappen und auswählen.
fn show_area(app: &mut App) {
    let Some(id) = app.personal.clone() else { return };
    for f in [crate::model::ROOT_FOLDER.to_string(), id.clone()] {
        if let Some(x) = app.folder_mut(&f) {
            x.expanded = true;
        }
    }
    app.selected = Some(Node::Folder(id));
}

/// Sicherheit > Persönlichen Bereich anlegen. Mit gemerkter Anmeldung und Schlüsseldatei erst
/// Kennwort und Schlüsseldatei bestätigen (sonst gäbe es keine Wiederherstellung damit).
pub fn create(app: &mut App) {
    let Some(ops) = app.db.file() else { return };
    if ops.needs_keyfile_confirm() {
        let d = KeyfileConfirmDlg::new(app, Then::Create);
        app.open_dialog(Box::new(d));
        return;
    }
    finish_create(app);
}

fn finish_create(app: &mut App) {
    let Some(res) = app.db.file().map(|o| o.create_personal_area()) else { return };
    match res {
        Ok(code) => {
            app.reload_all();
            show_area(app);
            app.log("Info", t("Persönlichen Bereich angelegt.", "Personal area created."), LOG_TARGET);
            let keyfile = app.db.file().is_some_and(|f| f.me().uses_keyfile);
            show_code(app, code, CodeKind::Created, keyfile);
        }
        Err(e) => {
            // Der Code gälte nur, wenn der Bereich angekommen ist: statt seiner der Weg zu einem neuen
            let e = unclear_with(app, e, unclear_create_text());
            app.error(label_create(), &e)
        }
    }
}

/// Sicherheit > Neuen Wiederherstellungscode erzeugen: erst die Rückfrage, dann der neue Code einmal.
/// Mit gemerkter Anmeldung und Schlüsseldatei dazwischen Kennwort und Schlüsseldatei bestätigen:
/// der neue Schlüssel des Bereichs muss auch an die Schlüsseldatei.
pub fn renew_code(app: &mut App) {
    let text = format!("{}\n\n{}", t("Einen neuen Wiederherstellungscode erzeugen?", "Create a new recovery code?"), renew_warning());
    app.ask(
        t("Wiederherstellungscode", "Recovery code"),
        &text,
        Box::new(|app: &mut App| {
            if app.db.file().is_some_and(|o| o.needs_keyfile_confirm()) {
                let d = KeyfileConfirmDlg::new(app, Then::Renew);
                app.open_dialog(Box::new(d));
                return;
            }
            finish_renew(app);
        }),
    );
}

fn finish_renew(app: &mut App) {
    let Some(res) = app.db.file().map(|o| o.new_recovery_code()) else { return };
    match res {
        Ok(code) => {
            app.log("Info", t("Neuer Wiederherstellungscode erzeugt.", "New recovery code created."), LOG_TARGET);
            show_code(app, code, CodeKind::Renewed, false);
        }
        Err(e) => {
            let e = unclear_upload(app, e);
            app.error(t("Wiederherstellungscode", "Recovery code"), &e)
        }
    }
}

/// Text, wenn unklar ist, ob ein neuer Schlüssel des Bereichs beim Server angekommen ist.
pub fn unclear_text() -> String {
    tf(
        "Ob der neue Schlüssel beim Server angekommen ist, ist unklar. Bitte unter Sicherheit > {} einen neuen Code anlegen.",
        "It is unclear whether the new key reached the server. Please create a new code under Security > {}.",
        &[label_new_code().trim_end_matches('…')],
    )
}

/// Text, wenn unklar ist, ob ein neu angelegter Bereich beim Server angekommen ist.
pub fn unclear_create_text() -> String {
    tf(
        "Ob der Bereich beim Server angekommen ist, ist unklar. Steht nach dem Wiederverbinden \"Persönlich\" im Baum, unter Sicherheit > {} einen Wiederherstellungscode anlegen: den ersten Code hat niemand gesehen. Sonst den Bereich noch einmal anlegen.",
        "It is unclear whether the area reached the server. If \"Personal\" is in the tree after reconnecting, create a recovery code under Security > {}: nobody has seen the first code. Otherwise create the area again.",
        &[label_new_code().trim_end_matches('…')],
    )
}

/// Fehler einer Änderung, die dem Bereich einen neuen Schlüssel und Code gibt: Scheiterte sie an
/// einer Server-Datenbank erst beim Hochladen (`RemoteOps::upload_tried`, und nicht `Kind::nothing_sent`
/// wie eine Ablehnung), kann der Server den neuen Stand schon haben, dessen Code niemand gesehen
/// hat. Dann der Hinweis dazu, im Fehlertext und im Logbuch (nie mit dem Code). Fehler davor
/// (falscher Code, Prüfung in der Datei) bleiben, wie sie sind.
pub fn unclear_upload(app: &mut App, e: Fault) -> String {
    unclear_with(app, e, unclear_text())
}

fn unclear_with(app: &mut App, e: Fault, note: String) -> String {
    // Nur wenn schon hochgeladen wurde: ein Fehler vorher (falscher Code, Prüfung in der Datei)
    // hat nichts geschickt
    let tried = app.db.remote().is_some_and(|r| r.upload_tried());
    if !tried || e.kind.nothing_sent() {
        return e.text;
    }
    app.log("Warning", &note, LOG_TARGET);
    format!("{e}\n\n{note}")
}

/// Nach dem Wechsel der Schlüsseldatei (`App::set_own_keyfile`, `create_own_keyfile`): der eigene
/// Bereich hat dabei einen neuen Schlüssel und einen neuen Code bekommen, der jetzt einmal kommt.
pub fn show_keyfile_code(app: &mut App, code: String, removed: bool) {
    app.log("Info", t("Neuer Wiederherstellungscode nach dem Wechsel der Schlüsseldatei.", "New recovery code after the key file change."), LOG_TARGET);
    let keyfile = app.db.file().is_some_and(|f| f.me().uses_keyfile);
    show_code(app, code, if removed { CodeKind::KeyfileRemoved } else { CodeKind::Keyfile }, keyfile);
}

/// Sicherheit > wiederherstellen bzw. verwerfen: der Dialog zum gesperrten Bereich. Mit gemerkter
/// Anmeldung und Schlüsseldatei erst Kennwort und Schlüsseldatei bestätigen: die Wiederherstellung
/// bindet den Bereich an die jetzige Schlüsseldatei.
pub fn open_restore(app: &mut App) {
    if app.db.file().is_some_and(|o| o.needs_keyfile_confirm()) {
        let d = KeyfileConfirmDlg::new(app, Then::Restore);
        app.open_dialog(Box::new(d));
        return;
    }
    if let Some(d) = RestoreDlg::new(app) {
        app.open_dialog(Box::new(d));
    }
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=personalrestore`): der Wiederherstellen-Dialog mit beiden Wegen,
/// unabhängig vom Stand der Demo (dort ist der Bereich offen).
pub fn demo_restore(app: &mut App) {
    let d = RestoreDlg::with_state(app, true, true);
    app.open_dialog(Box::new(d));
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=personallost`): ohne jeden Weg zurück, mit offener Rückfrage
/// zum Verwerfen.
pub fn demo_lost(app: &mut App) {
    let mut d = RestoreDlg::with_state(app, false, false);
    d.confirm_discard = true;
    app.open_dialog(Box::new(d));
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=personalcode`): ein neuer Code für den Bereich des Demo-Kontos.
pub fn demo_code(app: &mut App) {
    if let Some(Ok(code)) = app.db.file().map(|o| o.new_recovery_code()) {
        let keyfile = app.db.file().is_some_and(|f| f.me().uses_keyfile);
        show_code(app, code, CodeKind::Created, keyfile);
    }
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=personal`): Baum mit aufgeklapptem Bereich.
pub fn demo_tree(app: &mut App) {
    show_area(app);
}

// ---------------------------------------------------------------------------

/// Noch nicht bestätigter Wiederherstellungscode (`App::pending_code`): bis "Ich habe den Code
/// gesichert" steht er hier, damit er nach dem Sperren wiederkommt (`reopen_pending`). Beim
/// Umschalten oder Schließen der Datenbank und beim Beenden geht er verloren, mit Hinweis
/// (`drop_pending`), nie mit dem Code selbst.
pub struct PendingCode {
    pub db_id: String,
    pub code: String,
    pub kind: CodeKind,
    pub keyfile: bool,
    /// Beenden angefragt: der Code-Dialog fragt, ob trotzdem beendet wird
    pub quit_asked: bool,
}

/// Hinweis, wenn ein Code unbestätigt verloren geht (Logbuch und Statuszeile).
pub fn unconfirmed_note() -> String {
    tf(
        "Der Wiederherstellungscode wurde nicht bestätigt. Unter Sicherheit > {} gibt es einen neuen.",
        "The recovery code was not confirmed. Security > {} creates a new one.",
        &[label_new_code().trim_end_matches('…')],
    )
}

/// Frage im Code-Dialog, wenn beendet werden soll.
pub fn quit_question() -> &'static str {
    t("Der Wiederherstellungscode ist noch nicht bestätigt. Trotzdem beenden?", "The recovery code has not been confirmed yet. Quit anyway?")
}

/// Anlass, zu dem der Code-Dialog einen Code zeigt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeKind {
    /// Bereich angelegt
    Created,
    /// Sicherheit > Neuen Wiederherstellungscode erzeugen
    Renewed,
    /// Neue Schlüsseldatei: neuer Schlüssel des Bereichs, also neuer Code
    Keyfile,
    /// Schlüsseldatei entfernt: ebenso, und der Code ist danach der einzige Weg zurück
    KeyfileRemoved,
    /// Wiederhergestellt, dabei an eine andere oder keine Schlüsseldatei gebunden: neuer Schlüssel
    Restored,
}

/// Code merken und den Dialog öffnen.
fn show_code(app: &mut App, code: String, kind: CodeKind, keyfile: bool) {
    let db_id = app.db.file().map(|f| f.db_id()).unwrap_or_default();
    app.pending_code = Some(PendingCode { db_id, code: code.clone(), kind, keyfile, quit_asked: false });
    app.open_dialog(Box::new(CodeDlg::new(code, kind, keyfile)));
}

/// Nach dem Entsperren derselben Datenbank: der unbestätigte Code kommt wieder (das Sperren hat
/// den Dialog geschlossen).
pub fn reopen_pending(app: &mut App) {
    let id = app.db.file().map(|f| f.db_id());
    let Some(p) = app.pending_code.as_mut().filter(|p| Some(&p.db_id) == id.as_ref()) else { return };
    p.quit_asked = false;
    let d = CodeDlg::new(p.code.clone(), p.kind, p.keyfile);
    app.open_dialog(Box::new(d));
}

/// Der unbestätigte Code geht verloren (Datenbank umgeschaltet, geschlossen, Programmende): weg
/// damit, Hinweis ins Logbuch der bisherigen Datenbank und in die Statuszeile.
pub fn drop_pending(app: &mut App) {
    if app.pending_code.take().is_some() {
        app.log("Warning", &unconfirmed_note(), LOG_TARGET);
    }
}

/// Zeigt den Wiederherstellungscode genau einmal: nach dem Anlegen, Erneuern oder dem Wechsel der
/// Schlüsseldatei. Modal, ohne
/// Schließen-Knopf und ohne Esc; zu geht er nur mit "Ich habe den Code gesichert". Danach ist der
/// Code weg, kein Weg öffnet ihn wieder. Bis dahin steht er auch in `App::pending_code`: das
/// Sperren schließt den Dialog, das Entsperren bringt ihn zurück.
pub struct CodeDlg {
    pub code: String,
    /// Anlass (Kopfzeile, Hinweise)
    kind: CodeKind,
    /// Das Konto benutzt eine Schlüsseldatei (zweiter Weg zurück)
    keyfile: bool,
    copied: bool,
}

impl CodeDlg {
    pub fn new(code: String, kind: CodeKind, keyfile: bool) -> Self {
        CodeDlg { code, kind, keyfile, copied: false }
    }

    #[cfg(test)]
    pub fn kind(&self) -> CodeKind {
        self.kind
    }
}

impl DialogView for CodeDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let pal = app.pal;
        let title = t("Wiederherstellungscode", "Recovery code");
        let id = egui::Id::unique("personal-code-dlg");
        crate::dialogs::accounts::modal_layer(ctx, id);
        let mut done = false;
        let quit_asked = app.pending_code.as_ref().is_some_and(|p| p.quit_asked);
        let mut quit: Option<bool> = None;
        let win = egui::Window::new(title)
            .id(id)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(520.0)
            .max_width(520.0)
            .order(egui::Order::Foreground);
        crate::ui_util::titled(ctx, win, Glyph::Key, title, None, |ui| {
            let head = match self.kind {
                CodeKind::Created => t(
                    "Dein persönlicher Bereich ist angelegt. Nur du kannst ihn öffnen, auch Administratoren nicht. Mit einem Notfallschlüssel kann die Firma ihn nach dem Sperren deines Kontos übernehmen.",
                    "Your personal area has been created. Only you can open it, administrators cannot either. With an emergency key the company can take it over after your account is blocked.",
                )
                .to_string(),
                CodeKind::Renewed => format!("{} {}", t("Neuer Wiederherstellungscode erzeugt.", "New recovery code created."), renew_warning()),
                CodeKind::Keyfile => format!(
                    "{} {}",
                    t(
                        "Neue Schlüsseldatei gespeichert. Dein persönlicher Bereich hat dazu einen neuen Wiederherstellungscode bekommen.",
                        "New key file saved. Your personal area got a new recovery code as well.",
                    ),
                    renew_warning()
                ),
                CodeKind::KeyfileRemoved => t(
                    "Schlüsseldatei entfernt. Dein persönlicher Bereich hat dazu einen neuen Wiederherstellungscode bekommen. Ohne Schlüsseldatei ist dieser Code der einzige Weg zurück nach einem Reset.",
                    "Key file removed. Your personal area got a new recovery code as well. Without a key file this code is the only way back after a reset.",
                )
                .to_string(),
                CodeKind::Restored => t(
                    "Bereich wiederhergestellt. Er hat dabei einen neuen Schlüssel und einen neuen Wiederherstellungscode bekommen.",
                    "Area restored. It got a new key and a new recovery code.",
                )
                .to_string(),
            };
            ui.add(egui::Label::new(head).wrap());
            ui.add_space(8.0);
            ui.label(t("Dein Wiederherstellungscode:", "Your recovery code:"));
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(&self.code).monospace().size(17.0).strong()).selectable(true));
                ui.add_space(8.0);
                if crate::ui_util::icon_button(ui, Glyph::Copy, t("Kopieren", "Copy"), true).clicked() {
                    ui.ctx().copy_text(self.code.clone());
                    self.copied = true;
                }
                if self.copied {
                    ui.label(RichText::new(t("kopiert", "copied")).color(pal.text_weak));
                }
            });
            ui.add_space(8.0);
            ui.add(
                egui::Label::new(t(
                    "Schreib ihn auf oder lege ihn in einem Kennwortmanager ab. Er wird nur jetzt angezeigt und nirgends gespeichert. Mit ihm öffnest du den Bereich wieder, wenn ein Administrator dein Kennwort zurücksetzt.",
                    "Write it down or store it in a password manager. It is shown only now and stored nowhere. With it you open the area again if an administrator resets your password.",
                ))
                .wrap(),
            );
            let created = self.kind == CodeKind::Created;
            // Ohne Schlüsseldatei ist der Code der einzige Weg zurück: deutlich sagen
            if matches!(self.kind, CodeKind::Created | CodeKind::KeyfileRemoved | CodeKind::Restored) && !self.keyfile {
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(t(
                            "Ohne Schlüsseldatei ist der Bereich nach einem Kennwort-Reset durch einen Administrator verloren, wenn dieser Code fehlt.",
                            "Without a key file the area is lost after an administrator resets your password, unless you have this code.",
                        ))
                        .color(pal.danger),
                    )
                    .wrap(),
                );
            } else if created {
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(t("Mit deiner Schlüsseldatei geht es auch.", "Your key file works as well.")).color(pal.text_weak)).wrap());
            }
            ui.add_space(10.0);
            ui.separator();
            if quit_asked {
                ui.add(egui::Label::new(RichText::new(quit_question()).color(pal.danger)).wrap());
                crate::ui_util::footer_row(ui, |ui| {
                    let (q, b) = crate::ui_util::main_and_cancel(ui, t("Trotzdem beenden", "Quit anyway"), true, t("Zurück", "Back"));
                    if q.clicked() {
                        quit = Some(true);
                    }
                    if b.clicked() {
                        quit = Some(false);
                    }
                });
                ui.add_space(4.0);
            }
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::ui_util::icon_button(ui, Glyph::Check, code_saved(), true).clicked() {
                    done = true;
                }
            });
        });
        match quit {
            Some(true) => {
                app.quit_confirmed = true;
                app.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Some(false) => {
                if let Some(p) = app.pending_code.as_mut() {
                    p.quit_asked = false;
                }
            }
            None => {}
        }
        if done {
            // Der Code bleibt nirgends stehen
            self.code.clear();
            app.pending_code = None;
            return false;
        }
        true
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

// ---------------------------------------------------------------------------

/// Was nach dem Bestätigen von Kennwort und Schlüsseldatei geschieht.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Create,
    Renew,
    Restore,
}

/// Gemerkte Anmeldung mit Schlüsseldatei: vor dem Anlegen und vor einem neuen Code (neuer
/// Schlüssel des Bereichs) einmal Kennwort und Schlüsseldatei bestätigen (`confirm_own_keyfile`),
/// danach geht es weiter.
pub struct KeyfileConfirmDlg {
    pub password: String,
    pub path: String,
    pub error: Option<String>,
    pub then: Then,
    focus: bool,
}

impl KeyfileConfirmDlg {
    pub fn new(app: &App, then: Then) -> Self {
        let path = app.db_reg.list.get(app.db_reg.active).map(|e| e.keyfile.trim().to_string()).unwrap_or_default();
        KeyfileConfirmDlg { password: String::new(), path, error: None, then, focus: true }
    }

    /// "Weiter": prüfen, dann anlegen bzw. erneuern. `true`: der Dialog bleibt offen (mit Meldung).
    pub fn submit(&mut self, app: &mut App) -> bool {
        if self.password.is_empty() {
            self.error = Some(t("Bitte das Kennwort eingeben.", "Please enter the password.").into());
            return true;
        }
        if self.path.trim().is_empty() {
            self.error = Some(t("Bitte die Schlüsseldatei angeben.", "Please select the key file.").into());
            return true;
        }
        let res = crate::dbfile::file::keyfile_hash(std::path::Path::new(self.path.trim())).and_then(|hash| {
            let login = crate::dbfile::file::Login { password: self.password.clone(), keyfile: Some(hash), ..Default::default() };
            app.db.file().ok_or_else(|| t("Keine Datenbank geöffnet.", "No database open.").to_string())?.confirm_own_keyfile(&login)
        });
        self.password.clear();
        match res {
            Ok(()) => {
                match self.then {
                    Then::Create => finish_create(app),
                    Then::Renew => finish_renew(app),
                    Then::Restore => open_restore(app),
                }
                false
            }
            Err(e) => {
                self.error = Some(e.into());
                true
            }
        }
    }
}

impl DialogView for KeyfileConfirmDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let pal = app.pal;
        let title = match self.then {
            Then::Create => label_create(),
            Then::Renew => label_new_code().trim_end_matches('…'),
            Then::Restore => label_restore().trim_end_matches('…'),
        };
        let mut open = true;
        let (mut ok, mut cancel) = (false, false);
        let win = egui::Window::new(title)
            .id(egui::Id::unique("personal-keyfile-dlg"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(480.0)
            .max_width(480.0);
        crate::ui_util::titled(ctx, win, Glyph::Key, title, Some(&mut open), |ui| {
            ui.add(
                egui::Label::new(t(
                    "Du bist mit gemerkter Anmeldung angemeldet. Damit sich der Bereich später auch mit deiner Schlüsseldatei wiederherstellen lässt, bitte einmal Kennwort und Schlüsseldatei bestätigen.",
                    "You are signed in with a remembered sign-in. So that the area can later also be restored with your key file, please confirm your password and key file once.",
                ))
                .wrap(),
            );
            ui.add_space(8.0);
            egui::Grid::new("personal-keyfile-grid").num_columns(2).spacing(vec2(10.0, 6.0)).show(ui, |ui| {
                ui.label(t("Kennwort:", "Password:"));
                let r = ui.add(egui::TextEdit::singleline(&mut self.password).password(true).desired_width(300.0));
                if std::mem::take(&mut self.focus) {
                    r.request_focus();
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    ok = true;
                }
                ui.end_row();
                ui.label(t("Schlüsseldatei:", "Key file:"));
                ui.allocate_ui(vec2(300.0, 24.0), |ui| crate::ui_util::path_picker(ui, &mut self.path, false, true, t("Wählen", "Browse")));
                ui.end_row();
            });
            if let Some(e) = &self.error {
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(e.as_str()).color(pal.danger)).wrap());
            }
            ui.add_space(8.0);
            ui.separator();
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), true).clicked() {
                    cancel = true;
                }
                if crate::ui_util::icon_button(ui, Glyph::Check, t("Weiter", "Continue"), true).clicked() {
                    ok = true;
                }
            });
        });
        if ok {
            return self.submit(app);
        }
        if cancel {
            return false;
        }
        open
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Code,
    Keyfile,
}

/// Gesperrter eigener Bereich: wiederherstellen mit Wiederherstellungscode oder Schlüsseldatei,
/// je nachdem, was hinterlegt ist. Gibt es keinen Weg (oder sind Code und Datei verloren), erklärt
/// er das und bietet nach einer ausdrücklichen Rückfrage, die den Verlust nennt, das Verwerfen an.
pub struct RestoreDlg {
    has_code: bool,
    has_keyfile: bool,
    pub via: Via,
    pub code: String,
    pub path: String,
    pub error: Option<String>,
    /// Rückfrage zum Verwerfen offen
    pub confirm_discard: bool,
    /// Grund, warum gerade nichts geht (ohne eigenen Schlüssel, offline)
    blocked: Option<String>,
}

impl RestoreDlg {
    /// Nach dem Stand der Datei; `None`, wenn der Bereich nicht gesperrt ist.
    pub fn new(app: &App) -> Option<Self> {
        match app.db.file()?.personal_state() {
            PersonalState::Locked { has_code, has_keyfile_recovery, .. } => Some(Self::with_state(app, has_code, has_keyfile_recovery)),
            _ => None,
        }
    }

    pub fn with_state(app: &App, has_code: bool, has_keyfile: bool) -> Self {
        let path = app.db_reg.list.get(app.db_reg.active).map(|e| e.keyfile.trim().to_string()).unwrap_or_default();
        let blocked = if offline(app) {
            Some(offline_text())
        } else if !app.db.file().is_some_and(|f| f.own_key()) {
            Some(crate::dbfile::personal::need_own_key().text)
        } else {
            None
        };
        RestoreDlg {
            has_code,
            has_keyfile,
            via: if has_code { Via::Code } else { Via::Keyfile },
            code: String::new(),
            path,
            error: None,
            confirm_discard: false,
            blocked,
        }
    }

    fn recoverable(&self) -> bool {
        self.has_code || self.has_keyfile
    }

    /// "Wiederherstellen". `true`: der Dialog bleibt offen (mit Meldung).
    pub fn restore(&mut self, app: &mut App) -> bool {
        let Some(ops) = app.db.file() else { return false };
        let res = match self.via {
            Via::Code if self.code.trim().is_empty() => Err(t("Bitte den Wiederherstellungscode eingeben.", "Please enter the recovery code.").into()),
            Via::Code => ops.restore_personal_area_with_code(self.code.trim()),
            Via::Keyfile if self.path.trim().is_empty() => Err(t("Bitte die Schlüsseldatei angeben.", "Please select the key file.").into()),
            Via::Keyfile => crate::dbfile::file::keyfile_hash(std::path::Path::new(self.path.trim())).and_then(|h| ops.restore_personal_area(&h)),
        };
        match res {
            Ok(code) => {
                self.code.clear();
                app.reload_all();
                show_area(app);
                app.log("Info", t("Persönlichen Bereich wiederhergestellt.", "Personal area restored."), LOG_TARGET);
                // Neue Bindung an eine Schlüsseldatei: neuer Schlüssel, neuer Code, jetzt einmal
                if let Some(code) = code {
                    let keyfile = app.db.file().is_some_and(|f| f.me().uses_keyfile);
                    show_code(app, code, CodeKind::Restored, keyfile);
                }
                false
            }
            Err(e) => {
                self.error = Some(unclear_upload(app, e));
                true
            }
        }
    }

    /// "Endgültig verwerfen" nach der Rückfrage. `true`: der Dialog bleibt offen (mit Meldung).
    pub fn discard(&mut self, app: &mut App) -> bool {
        if !self.confirm_discard {
            return true;
        }
        self.confirm_discard = false;
        let Some(res) = app.db.file().map(|o| o.discard_own_personal_area()) else { return false };
        match res {
            Ok(()) => {
                app.reload_all();
                app.log("Info", t("Gesperrten persönlichen Bereich verworfen.", "Locked personal area discarded."), LOG_TARGET);
                app.info(
                    label_discard(),
                    &tf(
                        "Der gesperrte Bereich ist verworfen. Unter Sicherheit > {} kannst du einen neuen anlegen.",
                        "The locked area has been discarded. Under Security > {} you can create a new one.",
                        &[label_create()],
                    ),
                );
                false
            }
            Err(e) => {
                self.error = Some(e.into());
                true
            }
        }
    }
}

enum RestoreAct {
    Restore,
    AskDiscard,
    Discard,
    CancelDiscard,
    Close,
}

impl DialogView for RestoreDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let pal = app.pal;
        let title = if self.recoverable() { t("Persönlichen Bereich wiederherstellen", "Restore personal area") } else { t("Gesperrten Bereich verwerfen", "Discard locked area") };
        let mut open = true;
        let mut act: Option<RestoreAct> = None;
        let can = self.blocked.is_none();
        let win = egui::Window::new(title)
            .id(egui::Id::unique("personal-restore-dlg"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(540.0)
            .max_width(540.0);
        crate::ui_util::titled(ctx, win, if self.recoverable() { Glyph::Refresh } else { Glyph::Delete }, title, Some(&mut open), |ui| {
            let intro = if self.recoverable() {
                t(
                    "Dein persönlicher Bereich ist gesperrt, etwa weil ein Administrator dein Kennwort zurückgesetzt hat. Nur du kannst ihn wieder öffnen.",
                    "Your personal area is locked, for example because an administrator reset your password. Only you can open it again.",
                )
            } else {
                t(
                    "Dein persönlicher Bereich ist gesperrt, etwa weil ein Administrator dein Kennwort zurückgesetzt hat.",
                    "Your personal area is locked, for example because an administrator reset your password.",
                )
            };
            ui.add(egui::Label::new(intro).wrap());
            if let Some(b) = &self.blocked {
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(b.as_str()).color(pal.danger)).wrap());
            }
            ui.add_space(8.0);
            if self.recoverable() {
                ui.add_enabled_ui(can && !self.confirm_discard, |ui| {
                    if self.has_code {
                        ui.radio_value(&mut self.via, Via::Code, via_code());
                        ui.horizontal(|ui| {
                            ui.add_space(24.0);
                            let r = ui.add_enabled(
                                self.via == Via::Code,
                                egui::TextEdit::singleline(&mut self.code).font(egui::TextStyle::Monospace).desired_width(330.0).hint_text("XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XX"),
                            );
                            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                act = Some(RestoreAct::Restore);
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.add_space(24.0);
                            ui.label(RichText::new(t("Groß- und Kleinschreibung, Leerzeichen und Bindestriche sind egal.", "Case, spaces and hyphens do not matter.")).color(pal.text_weak));
                        });
                        ui.add_space(4.0);
                    }
                    if self.has_keyfile {
                        ui.radio_value(&mut self.via, Via::Keyfile, via_keyfile());
                        ui.horizontal(|ui| {
                            ui.add_space(24.0);
                            ui.allocate_ui(vec2(440.0, 24.0), |ui| crate::ui_util::path_picker(ui, &mut self.path, false, self.via == Via::Keyfile, t("Wählen", "Browse")));
                        });
                        ui.horizontal(|ui| {
                            ui.add_space(24.0);
                            ui.label(RichText::new(t("Die Schlüsseldatei, die dein Konto vor dem Reset benutzt hat.", "The key file your account used before the reset.")).color(pal.text_weak));
                        });
                    }
                });
            } else {
                ui.add(egui::Label::new(nothing_left()).wrap());
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(RichText::new(t("Du kannst ihn verwerfen und danach einen neuen anlegen.", "You can discard it and then create a new one.")).color(pal.text_weak))
                        .wrap(),
                );
            }
            if let Some(e) = &self.error {
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(e.as_str()).color(pal.danger)).wrap());
            }
            ui.add_space(8.0);
            ui.separator();
            if self.confirm_discard {
                ui.add(egui::Label::new(RichText::new(discard_loss()).color(pal.danger)).wrap());
                ui.add_space(4.0);
                crate::ui_util::footer_row(ui, |ui| {
                    let r = crate::ui_util::button_group(ui, &[(&Glyph::Delete, discard_final(), can), (&Glyph::Cancel, t("Abbrechen", "Cancel"), true)]);
                    if r[0].clicked() {
                        act = Some(RestoreAct::Discard);
                    }
                    if r[1].clicked() {
                        act = Some(RestoreAct::CancelDiscard);
                    }
                });
                return;
            }
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::ui_util::icon_button(ui, Glyph::Exit, t("Schließen", "Close"), true).clicked() {
                    act = Some(RestoreAct::Close);
                }
                if self.recoverable() && crate::ui_util::icon_button(ui, Glyph::Refresh, restore_button(), can).clicked() {
                    act = Some(RestoreAct::Restore);
                }
                // Links: der letzte Ausweg, auch wenn Code und Schlüsseldatei verloren sind
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let tip = t(
                        "Nur wenn Wiederherstellungscode und Schlüsseldatei verloren sind. Fragt vorher nach.",
                        "Only if the recovery code and key file are lost. Asks first.",
                    );
                    if crate::ui_util::icon_button(ui, Glyph::Delete, discard_button(), can).on_hover_text(tip).clicked() {
                        act = Some(RestoreAct::AskDiscard);
                    }
                });
            });
        });
        match act {
            None => {}
            Some(RestoreAct::Restore) => return self.restore(app),
            Some(RestoreAct::AskDiscard) => {
                self.error = None;
                self.confirm_discard = true;
            }
            Some(RestoreAct::Discard) => return self.discard(app),
            Some(RestoreAct::CancelDiscard) => self.confirm_discard = false,
            Some(RestoreAct::Close) => return false,
        }
        open
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}
