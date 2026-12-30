//! Sicherheit > Superadmin aktivieren… und Superadmin neu einrichten… (nur Administratoren): das
//! Notfallkonto der Firma mit der aktuellen Notfalldatei anlegen oder ihm ein neues Kennwort und
//! eine neue Schlüsseldatei geben. Die Schlüsseldatei schreibt nur dieser Dialog, nie über eine
//! vorhandene. Die Regeln stehen in `dbfile::superadmin`.
use std::path::{Path, PathBuf};

use crate::app::{App, DialogView};
use crate::dbfile::superadmin::SuperadminInfo;
use crate::dialogs::escrow::{pick_key_file, read_file, upload_unclear};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::ui_util;
use egui::{vec2, RichText};

/// Vorschlag beim Speichern der neuen Schlüsseldatei.
pub const KEYFILE_NAME: &str = "superadmin.key";

/// Menüpunkt: "aktivieren", solange es keinen Eintrag gibt, sonst "neu einrichten" (auch bei
/// einem ungültigen). Nach dem Stand in `App::superadmin`, ohne die Datei zu lesen.
pub fn label(app: &App) -> &'static str {
    if app.superadmin.is_some() {
        t("Superadmin neu einrichten…", "Set up superadmin again…")
    } else {
        t("Superadmin aktivieren…", "Activate superadmin…")
    }
}

/// Menüpunkt zeigen? Nicht, wenn der Superadmin selbst angemeldet ist: sich selbst setzt er nicht
/// zurück (das lehnt die Datenbank ohnehin ab).
pub fn menu_visible(app: &App) -> bool {
    match (&app.superadmin, app.db.file()) {
        (Some(s), Some(f)) => f.me().id != s.id,
        _ => true,
    }
}

/// Hinweis am ausgegrauten Menüpunkt.
pub fn no_escrow_text() -> &'static str {
    t(
        "Zuerst einen Notfallschlüssel einrichten (Sicherheit > Notfallschlüssel…). Ohne Notfalldatei gibt es keinen Superadmin.",
        "First set up an emergency key (Security > Emergency key…). There is no superadmin without an emergency key file.",
    )
}

pub fn password_mismatch() -> &'static str {
    t("Die Kennwörter stimmen nicht überein.", "The passwords do not match.")
}

fn explain_text(reset: bool) -> &'static str {
    if reset {
        t(
            "Der Superadmin bekommt ein neues Kennwort und eine neue Schlüsseldatei, etwa wenn die bisherigen verloren sind. Die bisherigen gelten danach nicht mehr, ein OTP des Kontos wird aufgehoben. Gebraucht wird die aktuelle Notfalldatei aus dem Tresor.\n\n\
             Kennwort und neue Schlüsseldatei gehören wieder in den Tresor, getrennt von der Notfalldatei.",
            "The superadmin gets a new password and a new key file, for example when the previous ones are lost. The previous ones no longer work afterwards, an OTP of the account is cleared. This needs the current emergency key file from the vault.\n\n\
             The password and the new key file belong in the vault again, separate from the emergency key file.",
        )
    } else {
        t(
            "Der Superadmin ist das Notfallkonto der Firma: ein Administrator, den kein anderes Konto sperren, herabstufen, entfernen oder zurücksetzen kann. Gebraucht wird er nur, wenn kein Administrator mehr hineinkommt.\n\n\
             Angelegt wird er mit der aktuellen Notfalldatei aus dem Tresor. Er meldet sich mit dem Benutzernamen \"superadmin\", einem Kennwort und einer eigenen Schlüsseldatei an, die Notfalldatei braucht er dafür nicht.\n\n\
             Kennwort und Schlüsseldatei gehören in den Tresor, getrennt von der Notfalldatei. Sind sie verloren, richtet ein Administrator den Superadmin mit der Notfalldatei neu ein; kommt dann keiner mehr hinein, bleibt nur die Sicherung.",
            "The superadmin is the company's emergency account: an administrator that no other account can block, demote, remove or reset. It is only needed when no administrator can get in any more.\n\n\
             It is created with the current emergency key file from the vault. It signs in with the user name \"superadmin\", a password and its own key file, it does not need the emergency key file for that.\n\n\
             The password and the key file belong in the vault, separate from the emergency key file. If they are lost, an administrator sets up the superadmin again with the emergency key file; if then nobody can get in any more, only the backup is left.",
        )
    }
}

/// Sicherheit > Superadmin…, nur für Administratoren mit eingerichtetem Notfallschlüssel (sonst
/// passiert nichts).
pub fn open(app: &mut App) {
    if crate::dialogs::users::can_manage_users(app) && app.escrow_set {
        let d = SuperadminDlg::new(app);
        app.open_dialog(Box::new(d));
    }
}

fn ops(app: &App) -> Result<&dyn crate::store::FileOps, String> {
    app.db.file().ok_or_else(|| t("Keine Datenbank geöffnet.", "No database open.").to_string())
}

/// Hinweis, wenn offen ist, ob der Server den Vorgang hat: die Schlüsseldatei bleibt liegen.
fn unclear_text(path: &str) -> String {
    tf(
        "Ob der Server den Superadmin übernommen hat, ist unklar. Die neue Schlüsseldatei bleibt deshalb liegen:\n{}\n\nSie mit dem Kennwort aufheben: hat der Server den Vorgang übernommen, meldet sich der Superadmin ab jetzt nur damit an. Sonst kann sie weg.",
        "It is unclear whether the server accepted the superadmin. The new key file is therefore kept:\n{}\n\nKeep it together with the password: if the server accepted the change, the superadmin signs in only with them from now on. Otherwise it can go.",
        &[path],
    )
}

/// Neue Schlüsseldatei nach `target` schreiben (nie über eine vorhandene), dann mit der
/// Notfalldatei `escrow_path` den Superadmin aktivieren oder (`reset`) neu einrichten. Scheitert
/// das sicher, wird die neue Datei wieder gelöscht; ist an einer Server-Datenbank offen, ob der
/// Server sie schon hat (`escrow::upload_unclear`), bleibt sie liegen und die Meldung sagt das.
/// Liefert den Hinweis mit dem Pfad.
pub fn set_up_to(app: &mut App, reset: bool, escrow_path: &Path, password: &str, target: &Path) -> Result<String, String> {
    ops(app)?;
    let escrow = read_file(escrow_path)?;
    let shown = target.display().to_string();
    // Erst den Namen belegen, dann hineinschreiben: so wird nie eine fremde Datei überschrieben
    std::fs::OpenOptions::new().write(true).create_new(true).open(target).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            tf(
                "Die Datei {} gibt es schon. Eine Schlüsseldatei wird nie überschrieben, bitte einen neuen Namen wählen.",
                "The file {} already exists. A key file is never overwritten, please choose a new name.",
                &[&shown],
            )
        } else {
            tf("Die Schlüsseldatei lässt sich nicht schreiben ({}): {}", "The key file cannot be written ({}): {}", &[&shown, &e.to_string()])
        }
    })?;
    let hash = crate::dbfile::file::create_keyfile(target).and_then(|_| crate::dbfile::file::keyfile_hash(target));
    let hash = match hash {
        Ok(h) => h,
        Err(e) => {
            let _ = std::fs::remove_file(target);
            return Err(e.text);
        }
    };
    let res = if reset { ops(app)?.reset_superadmin(&escrow, password, &hash) } else { ops(app)?.activate_superadmin(&escrow, password, &hash) };
    if let Err(e) = res {
        app.refresh_superadmin();
        if upload_unclear(app, &e) {
            let note = unclear_text(&shown);
            app.log("Warning", &note, "Remoteject.Superadmin");
            return Err(format!("{e}\n\n{note}"));
        }
        // Sicher nicht eingetragen: dann taugt die Datei nichts und soll nicht im Tresor landen
        let _ = std::fs::remove_file(target);
        return Err(e.text);
    }
    // Neues Konto (oder neue Freigaben): Liste und Menü-Stand neu
    app.reload_all();
    let head = if reset {
        t(
            "Superadmin neu eingerichtet. Ab jetzt gelten nur noch das neue Kennwort und diese Schlüsseldatei, ein OTP des Kontos ist aufgehoben.",
            "Superadmin set up again. From now on only the new password and this key file work, an OTP of the account is cleared.",
        )
    } else {
        t(
            "Superadmin aktiviert. Anmelden mit dem Benutzernamen \"superadmin\", dem Kennwort und dieser Schlüsseldatei.",
            "Superadmin activated. Sign in with the user name \"superadmin\", the password and this key file.",
        )
    };
    app.log("Info", head, "Remoteject.Superadmin");
    Ok(format!(
        "{head}\n\n{}",
        tf(
            "Die Schlüsseldatei liegt jetzt hier:\n{}\n\nKennwort und Schlüsseldatei in den Tresor legen, getrennt von der Notfalldatei, und die Datei hier löschen.",
            "The key file is now here:\n{}\n\nPut the password and the key file in the vault, separate from the emergency key file, and delete the file here.",
            &[&shown],
        )
    ))
}

fn save_keyfile(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).add_filter(t("Schlüsseldatei (*.key)", "Key file (*.key)"), &["key"]).set_file_name(KEYFILE_NAME).save_file()
}

#[derive(Clone, Copy)]
enum Act {
    PickEscrow,
    PickKeyfile,
    Submit,
    Close,
}

/// Dialog Superadmin aktivieren oder neu einrichten.
pub struct SuperadminDlg {
    /// Neu einrichten statt aktivieren (es gibt schon einen Eintrag)
    pub reset: bool,
    /// Eintrag beim Öffnen, für den Hinweis bei ungültigem Eintrag
    info: Option<SuperadminInfo>,
    pub escrow_path: Option<PathBuf>,
    pub pw1: String,
    pub pw2: String,
    pub keyfile_path: Option<PathBuf>,
    /// Erledigt: Hinweis mit dem Pfad der Schlüsseldatei
    pub done: Option<String>,
    pub error: Option<String>,
}

impl SuperadminDlg {
    pub fn new(app: &App) -> Self {
        let info = app.superadmin.clone();
        SuperadminDlg { reset: info.is_some(), info, escrow_path: None, pw1: String::new(), pw2: String::new(), keyfile_path: None, done: None, error: None }
    }

    fn ready(&self) -> bool {
        self.missing().is_none()
    }

    fn missing(&self) -> Option<String> {
        ui_util::missing(&[
            (self.escrow_path.is_none(), t("Notfalldatei", "Emergency file")),
            (self.keyfile_path.is_none(), t("Schlüsseldatei", "Key file")),
            (self.pw1.is_empty(), t("Kennwort", "Password")),
        ])
    }

    /// "Aktivieren" oder "Neu einrichten" mit den gewählten Dateien und dem Kennwort.
    pub fn submit(&mut self, app: &mut App) {
        let (Some(escrow), Some(target)) = (self.escrow_path.clone(), self.keyfile_path.clone()) else { return };
        if self.pw1 != self.pw2 {
            self.error = Some(password_mismatch().into());
            return;
        }
        match set_up_to(app, self.reset, &escrow, &self.pw1, &target) {
            Ok(m) => {
                self.error = None;
                self.pw1.clear();
                self.pw2.clear();
                self.done = Some(m);
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn path_row(ui: &mut egui::Ui, pal: &crate::theme::Palette, button: &str, path: Option<&Path>, empty: &str) -> bool {
        ui.horizontal(|ui| {
            let clicked = ui.button(button).clicked();
            match path {
                Some(p) => ui.add(egui::Label::new(p.display().to_string()).truncate()),
                None => ui.label(RichText::new(empty).color(pal.text_weak)),
            };
            clicked
        })
        .inner
    }
}

impl DialogView for SuperadminDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if !crate::dialogs::users::can_manage_users(app) {
            return false;
        }
        let pal = app.pal;
        let title = if self.reset { t("Superadmin neu einrichten", "Set up superadmin again") } else { t("Superadmin aktivieren", "Activate superadmin") };
        let mut open = true;
        let mut act: Option<Act> = None;
        let win = egui::Window::new(title)
            .id(egui::Id::unique("superadmin-dlg"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(540.0)
            .max_width(540.0);
        ui_util::titled(ctx, win, Glyph::Shield, title, Some(&mut open), |ui| {
            ui.set_width(ui.available_width());
            if let Some(m) = &self.done {
                ui.add(egui::Label::new(m.as_str()).wrap());
            } else {
                ui.add(egui::Label::new(explain_text(self.reset)).wrap());
                if self.info.as_ref().is_some_and(|i| !i.valid) {
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(t(
                                "Der Superadmin-Eintrag passt nicht zur Notfalldatei dieser Datenbank, das Konto ist deshalb nicht geschützt. Neu einrichten mit der aktuellen Notfalldatei schützt es wieder.",
                                "The superadmin entry does not match the emergency key file of this database, so the account is not protected. Setting it up again with the current emergency key file protects it again.",
                            ))
                            .color(pal.warn),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(8.0);
                egui::Grid::new("superadmin-felder").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
                    ui.label(t("Notfalldatei:", "Emergency key file:"));
                    if Self::path_row(ui, &pal, t("Auswählen…", "Choose…"), self.escrow_path.as_deref(), t("keine gewählt", "none chosen")) {
                        act = Some(Act::PickEscrow);
                    }
                    ui.end_row();
                    ui.label(t("Kennwort:", "Password:"));
                    ui_util::password_edit(ui, &mut self.pw1, 260.0, true, None);
                    ui.end_row();
                    ui.label(t("Wiederholen:", "Repeat:"));
                    ui_util::password_edit(ui, &mut self.pw2, 260.0, true, None);
                    ui.end_row();
                    ui.label(t("Neue Schlüsseldatei:", "New key file:"));
                    if Self::path_row(ui, &pal, t("Speicherort…", "Location…"), self.keyfile_path.as_deref(), t("noch kein Speicherort", "no location yet")) {
                        act = Some(Act::PickKeyfile);
                    }
                    ui.end_row();
                });
                ui.add_space(4.0);
                ui.label(RichText::new(t("Mindestens 8 Zeichen. Eine vorhandene Datei wird nie überschrieben.", "At least 8 characters. An existing file is never overwritten.")).color(pal.text_weak));
            }
            if let Some(e) = &self.error {
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(e.as_str()).color(pal.danger)).wrap());
            }
            ui.add_space(8.0);
            ui.separator();
            // Als Gruppe rechts: Hauptaktion links, Abbrechen oder Schließen ganz rechts
            ui_util::footer_row(ui, |ui| {
                if self.done.is_some() {
                    if ui_util::icon_button(ui, Glyph::Exit, t("Schließen", "Close"), true).clicked() {
                        act = Some(Act::Close);
                    }
                    return;
                }
                let main = if self.reset { t("Neu einrichten", "Set up again") } else { t("Aktivieren", "Activate") };
                let (m, c) = ui_util::main_or_why(ui, main, self.missing().as_deref(), t("Abbrechen", "Cancel"));
                if m.clicked() {
                    act = Some(Act::Submit);
                }
                if c.clicked() {
                    act = Some(Act::Close);
                }
            });
        });
        match act {
            None => {}
            Some(Act::PickEscrow) => {
                if let Some(p) = pick_key_file(t("Aktuelle Notfalldatei wählen", "Choose current emergency key file")) {
                    self.escrow_path = Some(p);
                }
            }
            Some(Act::PickKeyfile) => {
                if let Some(p) = save_keyfile(t("Neue Schlüsseldatei des Superadmin", "New key file of the superadmin")) {
                    self.keyfile_path = Some(p);
                }
            }
            Some(Act::Submit) => self.submit(app),
            Some(Act::Close) => return false,
        }
        open
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=superadmin`): Notfallschlüssel in der Demo eingerichtet (die
/// Datei wird nirgends abgelegt), der Dialog Superadmin aktivieren. Nur für Administratoren.
pub fn demo(app: &mut App) {
    if !crate::dialogs::users::can_manage_users(app) {
        return;
    }
    if let Some(ops) = app.db.file() {
        if ops.escrow_info().is_none() {
            let _ = ops.set_escrow(&crate::dbfile::escrow::new_escrow_file(), None);
        }
    }
    app.refresh_superadmin();
    open(app);
}
