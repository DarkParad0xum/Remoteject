//! Sicherheit > Notfallschlüssel (nur Administratoren): einrichten, Fingerabdruck und Unterzeichner
//! zeigen, wechseln, neu bestätigen. Die Notfalldatei schreibt nur dieser Dialog, nie über eine
//! vorhandene Datei. Übernehmen eines Bereichs steht in der "Benutzerverwaltung"
//! (`dialogs::accounts`).
use std::io::Write;
use std::path::Path;

use crate::app::{App, DialogView};
use crate::dbfile::escrow::{escrow_fingerprint, new_escrow_file, parse_escrow_file, EscrowInfo};
use crate::fault::Fault;
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::ui_util;
use egui::{vec2, RichText};

/// Vorschlag beim Speichern der Notfalldatei.
fn file_name() -> &'static str {
    t("Remoteject-Notfallschluessel.rdpmkey", "Remoteject-emergency-key.rdpmkey")
}

pub fn label() -> &'static str {
    t("Notfallschlüssel…", "Emergency key…")
}

/// Wofür der Notfallschlüssel ist, vor dem Einrichten.
pub fn explain_text() -> &'static str {
    t(
        "Mit dem Notfallschlüssel übernimmt ein Administrator den persönlichen Bereich eines gesperrten Kontos, etwa wenn jemand die Firma verlässt. Im Alltag ändert sich nichts: ohne die Notfalldatei kommt niemand in einen fremden Bereich, auch Administratoren nicht.\n\n\
         Nach dem Einrichten hinterlegt jedes Programm seinen persönlichen Bereich zusätzlich für diesen Schlüssel, ohne dass jemand etwas tun muss. Übernommen wird nur mit der Datei und nur von gesperrten Konten, es steht im Protokoll.\n\n\
         Die Notfalldatei gehört in den Tresor der Firma, am besten zwei Kopien an getrennten Orten, nie in den Datenordner. Ohne sie lässt sich kein Bereich übernehmen und der Notfallschlüssel nicht mehr wechseln.",
        "With the emergency key an administrator takes over the personal area of a blocked account, for example when someone leaves the company. Day to day nothing changes: without the emergency key file nobody gets into someone else's area, administrators neither.\n\n\
         After setting it up every program also stores its personal area for this key, without anyone having to do anything. Taking over needs the file and works only for blocked accounts, it is recorded in the audit log.\n\n\
         The emergency key file belongs in the company vault, ideally two copies in separate places, never in the data folder. Without it no area can be taken over and the emergency key can no longer be changed.",
    )
}

/// Sicherheit > "Notfallschlüssel…", nur für Administratoren (sonst passiert nichts).
pub fn open(app: &mut App) {
    if crate::dialogs::users::can_manage_users(app) {
        let d = EscrowDlg::new(app);
        app.open_dialog(Box::new(d));
    }
}

fn ops(app: &App) -> Result<&dyn crate::store::FileOps, String> {
    app.db.file().ok_or_else(|| t("Keine Datenbank geöffnet.", "No database open.").to_string())
}

pub(crate) fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| tf("Die Datei {} lässt sich nicht lesen: {}", "The file {} cannot be read: {}", &[&path.display().to_string(), &e.to_string()]))
}

/// Scheiterte eine Änderung an einer Server-Datenbank erst beim Hochladen (`upload_tried`), ohne
/// dass sicher ist, dass nichts ankam oder der Server ablehnte (`Kind::nothing_sent`)? Dann kann der
/// Server den neuen Stand schon haben (wie `personal::unclear_upload`).
pub(crate) fn upload_unclear(app: &App, e: &Fault) -> bool {
    app.db.remote().is_some_and(|r| r.upload_tried()) && !e.kind.nothing_sent()
}

/// Hinweis, wenn offen ist, ob der Server den neuen Notfallschlüssel hat: die Datei bleibt liegen.
pub fn unclear_text(path: &str, fp: &str) -> String {
    tf(
        "Ob der neue Notfallschlüssel beim Server angekommen ist, ist unklar. Die neue Notfalldatei bleibt deshalb liegen:\n{}\n\nSie aufheben und später Sicherheit > Notfallschlüssel öffnen: steht dort der Fingerabdruck {}, gilt diese Datei und gehört in den Tresor, sonst kann sie weg.",
        "It is unclear whether the new emergency key reached the server. The new emergency key file is therefore kept:\n{}\n\nKeep it and open Security > Emergency key later: if it shows the fingerprint {}, this file is the valid one and belongs in the vault, otherwise it can go.",
        &[path, fp],
    )
}

/// Neue Notfalldatei nach `target` schreiben (nie über eine vorhandene) und den Notfallschlüssel
/// damit einrichten oder, mit der bisherigen Datei `old`, wechseln. Scheitert das Schreiben in die
/// Datenbank sicher, wird die neue Datei wieder gelöscht; ist an einer Server-Datenbank offen, ob
/// der Server sie schon hat (`upload_unclear`), bleibt sie liegen und die Meldung sagt das. Liefert
/// den Hinweis mit Fingerabdruck und Pfad.
pub fn set_up_to(app: &mut App, target: &Path, old: Option<&[u8]>) -> Result<String, String> {
    ops(app)?;
    let bytes = new_escrow_file();
    let fp = escrow_fingerprint(&parse_escrow_file(&bytes)?.box_pub());
    let shown = target.display().to_string();
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(target).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            tf(
                "Die Datei {} gibt es schon. Eine Notfalldatei wird nie überschrieben, bitte einen neuen Namen wählen.",
                "The file {} already exists. An emergency key file is never overwritten, please choose a new name.",
                &[&shown],
            )
        } else {
            tf("Die Notfalldatei lässt sich nicht schreiben ({}): {}", "The emergency key file cannot be written ({}): {}", &[&shown, &e.to_string()])
        }
    })?;
    let written = f.write_all(&bytes).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = written {
        let _ = std::fs::remove_file(target);
        return Err(tf("Die Notfalldatei lässt sich nicht schreiben ({}): {}", "The emergency key file cannot be written ({}): {}", &[&shown, &e.to_string()]));
    }
    let res = ops(app)?.set_escrow(&bytes, old);
    // Sicherheit > Superadmin hängt am Notfallschlüssel
    app.refresh_superadmin();
    if let Err(e) = res {
        if upload_unclear(app, &e) {
            // Hat der Server den Schlüssel, wäre das die einzige Kopie: Entfernen geht nie, Wechseln
            // nur mit ihr
            let note = unclear_text(&shown, &fp);
            app.log("Warning", &note, "Remoteject.Escrow");
            return Err(format!("{e}\n\n{note}"));
        }
        // Sicher nicht eingetragen: dann taugt die Datei nichts und soll nicht im Tresor landen
        let _ = std::fs::remove_file(target);
        return Err(e.text);
    }
    let head = if old.is_some() {
        format!(
            "{} {}",
            tf("Notfallschlüssel gewechselt, Fingerabdruck {}.", "Emergency key changed, fingerprint {}.", &[&fp]),
            t(
                "Die bisherige Notfalldatei eine Weile im Tresor aufheben: bis sich alle neu angemeldet haben, hängen ihre Bereiche noch an ihr.",
                "Keep the previous emergency key file in the vault for a while: until everyone has signed in again, their areas still depend on it.",
            )
        )
    } else {
        tf("Notfallschlüssel eingerichtet, Fingerabdruck {}.", "Emergency key set up, fingerprint {}.", &[&fp])
    };
    Ok(format!(
        "{head}\n\n{}",
        tf(
            "Die Notfalldatei liegt jetzt hier:\n{}\n\nDatei in den Tresor legen (am besten zwei Kopien an getrennten Orten) und hier löschen.",
            "The emergency key file is now here:\n{}\n\nPut the file in the vault (ideally two copies in separate places) and delete it here.",
            &[&shown],
        )
    ))
}

/// Prüft vor dem Wechseln, ob `old` die bisherige Notfalldatei ist (Fingerabdruck wie
/// eingerichtet), damit keine neue Datei umsonst entsteht. Die eigentliche Prüfung macht
/// `set_escrow`.
fn check_old(info: Option<&EscrowInfo>, old: &[u8]) -> Result<(), String> {
    let fp = escrow_fingerprint(&parse_escrow_file(old)?.box_pub());
    if info.is_some_and(|i| i.fingerprint != fp) {
        return Err(t("Das ist nicht die bisherige Notfalldatei dieser Datenbank.", "This is not the previous emergency key file of this database.").into());
    }
    Ok(())
}

/// "Neu bestätigen" mit der aktuellen Notfalldatei `path`.
pub fn confirm_with(app: &App, path: &Path) -> Result<String, String> {
    let bytes = read_file(path)?;
    ops(app)?.confirm_escrow(&bytes)?;
    Ok(t(
        "Notfallschlüssel neu bestätigt. Die Programme hinterlegen ihren Bereich wieder dafür, sobald sie sich anmelden.",
        "Emergency key confirmed again. The programs store their area for it again as soon as they sign in.",
    )
    .into())
}

pub(crate) fn pick_key_file(title: &str) -> Option<std::path::PathBuf> {
    rfd::FileDialog::new().set_title(title).add_filter(t("Notfalldatei (*.rdpmkey)", "Emergency key file (*.rdpmkey)"), &["rdpmkey"]).pick_file()
}

fn save_key_file(title: &str) -> Option<std::path::PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter(t("Notfalldatei (*.rdpmkey)", "Emergency key file (*.rdpmkey)"), &["rdpmkey"])
        .set_file_name(file_name())
        .save_file()
}

enum Step {
    /// Stand: nicht eingerichtet (Erklärung) oder eingerichtet (Fingerabdruck)
    Info,
    /// Vor dem Wechseln: was gebraucht wird und welche Bereiche noch am bisherigen Schlüssel hängen
    Change,
    /// Eingerichtet oder gewechselt: Hinweis mit Pfad der neuen Datei
    Done(String),
}

#[derive(Clone, Copy)]
enum Act {
    SetUp,
    AskChange,
    Change,
    Confirm,
    Back,
    Close,
}

/// Dialog Notfallschlüssel.
pub struct EscrowDlg {
    info: Option<EscrowInfo>,
    waiting: Vec<String>,
    step: Step,
    /// Ergebnis von "Neu bestätigen" (im Stand angezeigt)
    note: Option<String>,
    error: Option<String>,
}

impl EscrowDlg {
    pub fn new(app: &App) -> Self {
        let mut d = EscrowDlg { info: None, waiting: Vec::new(), step: Step::Info, note: None, error: None };
        d.refresh(app);
        d
    }

    fn refresh(&mut self, app: &App) {
        let ops = app.db.file();
        self.info = ops.and_then(|o| o.escrow_info());
        self.waiting = ops.map(|o| o.escrow_waiting()).unwrap_or_default();
    }

    fn report(&mut self, app: &App, res: Result<String, String>, done: bool) {
        self.refresh(app);
        match res {
            Ok(m) if done => {
                self.error = None;
                self.step = Step::Done(m);
            }
            Ok(m) => {
                self.error = None;
                self.note = Some(m);
                self.step = Step::Info;
            }
            Err(e) => {
                self.note = None;
                self.error = Some(e);
            }
        }
    }

    /// "Einrichten…": Speicherort wählen, dann `set_up_to`.
    fn set_up(&mut self, app: &mut App) {
        let Some(target) = save_key_file(t("Neue Notfalldatei speichern", "Save new emergency key file")) else { return };
        let res = set_up_to(app, &target, None);
        self.report(app, res, true);
    }

    /// "Wechseln…": erst die bisherige Datei, dann der Speicherort der neuen.
    fn change(&mut self, app: &mut App) {
        let Some(old_path) = pick_key_file(t("Bisherige Notfalldatei wählen", "Choose previous emergency key file")) else { return };
        let old = match read_file(&old_path).and_then(|b| check_old(self.info.as_ref(), &b).map(|_| b)) {
            Ok(b) => b,
            Err(e) => return self.report(app, Err(e), false),
        };
        let Some(target) = save_key_file(t("Neue Notfalldatei speichern", "Save new emergency key file")) else { return };
        let res = set_up_to(app, &target, Some(&old));
        self.report(app, res, true);
    }

    /// "Neu bestätigen…": die aktuelle Notfalldatei wählen, dann `confirm_with`.
    fn confirm(&mut self, app: &App) {
        let Some(path) = pick_key_file(t("Aktuelle Notfalldatei wählen", "Choose current emergency key file")) else { return };
        let res = confirm_with(app, &path);
        self.report(app, res, false);
    }

    fn show_info(&self, ui: &mut egui::Ui, pal: &crate::theme::Palette) {
        let Some(info) = &self.info else {
            ui.add(egui::Label::new(explain_text()).wrap());
            return;
        };
        egui::Grid::new("escrow-info").num_columns(2).spacing(vec2(10.0, 6.0)).show(ui, |ui| {
            ui.label(t("Fingerabdruck:", "Fingerprint:"));
            ui.label(RichText::new(&info.fingerprint).monospace().strong());
            ui.end_row();
        });
        ui.add_space(4.0);
        // Leer: das Konto ist entfernt (oder unbekannt)
        let signer = if info.signer.is_empty() {
            t("Unterschrieben von einem entfernten Konto", "Signed by a removed account").to_string()
        } else {
            tf("Unterschrieben von {}", "Signed by {}", &[&info.signer])
        };
        ui.label(signer);
        ui.add_space(6.0);
        if info.confirmed {
            ui.add(
                egui::Label::new(
                    RichText::new(t(
                        "Eingerichtet: die Programme hinterlegen ihren persönlichen Bereich für diesen Schlüssel. Wechseln braucht die bisherige Notfalldatei aus dem Tresor.",
                        "Set up: the programs store their personal area for this key. Changing it needs the previous emergency key file from the vault.",
                    ))
                    .color(pal.text_weak),
                )
                .wrap(),
            );
        } else {
            ui.add(
                egui::Label::new(
                    RichText::new(t(
                        "Die Unterschrift gilt nicht mehr: das Konto, das ihn eingerichtet hat, ist entfernt oder kein Administrator mehr. Bis ein Administrator den Schlüssel neu bestätigt, hinterlegt niemand seinen Bereich dafür. Neu bestätigen braucht die aktuelle Notfalldatei aus dem Tresor.",
                        "The signature is no longer valid: the account that set it up is removed or no longer an administrator. Until an administrator confirms the key again, nobody stores their area for it. Confirming again needs the current emergency key file from the vault.",
                    ))
                    .color(pal.warn),
                )
                .wrap(),
            );
        }
    }

    fn show_change(&self, ui: &mut egui::Ui, pal: &crate::theme::Palette) {
        ui.add(
            egui::Label::new(t(
                "Zum Wechseln zuerst die bisherige Notfalldatei wählen, dann den Speicherort der neuen. Die Programme hinterlegen ihren Bereich danach für den neuen Schlüssel, sobald sie sich anmelden.",
                "To change it, first choose the previous emergency key file, then where to save the new one. The programs then store their area for the new key as soon as they sign in.",
            ))
            .wrap(),
        );
        ui.add_space(6.0);
        ui.add(
            egui::Label::new(
                RichText::new(t(
                    "Wer sich seit dem Wechsel nicht angemeldet hat, hängt bis zur nächsten Anmeldung noch am bisherigen Schlüssel. Wird so ein Konto vorher gesperrt, braucht das Übernehmen die bisherige Datei: sie deshalb eine Weile im Tresor aufheben.",
                    "Anyone who has not signed in since the change still depends on the previous key until their next sign-in. If such an account is blocked before that, taking it over needs the previous file: so keep it in the vault for a while.",
                ))
                .color(pal.warn),
            )
            .wrap(),
        );
        if !self.waiting.is_empty() {
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    RichText::new(tf(
                        "Diese gesperrten Konten haben ihren Bereich noch unter dem bisherigen Schlüssel hinterlegt: {}. Sie melden sich nicht mehr an, zum Übernehmen braucht es dort die bisherige Datei. Sie bis dahin im Tresor aufheben.",
                        "These blocked accounts still have their area stored under the previous key: {}. They no longer sign in, taking them over needs the previous file. Keep it in the vault until then.",
                        &[&self.waiting.join(", ")],
                    ))
                    .color(pal.warn),
                )
                .wrap(),
            );
        }
    }
}

impl DialogView for EscrowDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if !crate::dialogs::users::can_manage_users(app) {
            return false;
        }
        let pal = app.pal;
        let title = t("Notfallschlüssel", "Emergency key");
        let mut open = true;
        let mut act: Option<Act> = None;
        let win = egui::Window::new(title)
            .id(egui::Id::unique("escrow-dlg"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(540.0)
            .max_width(540.0);
        ui_util::titled(ctx, win, Glyph::Key, title, Some(&mut open), |ui| {
            ui.set_width(ui.available_width());
            match &self.step {
                Step::Info => self.show_info(ui, &pal),
                Step::Change => self.show_change(ui, &pal),
                Step::Done(m) => {
                    ui.add(egui::Label::new(m.as_str()).wrap());
                }
            }
            if let Some(n) = &self.note {
                ui.add_space(6.0);
                ui.add(egui::Label::new(n.as_str()).wrap());
            }
            if let Some(e) = &self.error {
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(e.as_str()).color(pal.danger)).wrap());
            }
            ui.add_space(8.0);
            ui.separator();
            // Als Gruppe rechts: Hauptaktionen links, Abbrechen oder Schließen ganz rechts
            ui_util::footer_row(ui, |ui| {
                let close_text = match (&self.step, &self.info) {
                    (Step::Info, None) | (Step::Change, _) => t("Abbrechen", "Cancel"),
                    _ => t("Schließen", "Close"),
                };
                let mut buttons: Vec<(&str, Act)> = Vec::new();
                match (&self.step, &self.info) {
                    (Step::Info, None) => buttons.push((t("Einrichten…", "Set up…"), Act::SetUp)),
                    (Step::Info, Some(info)) => {
                        if !info.confirmed {
                            buttons.push((t("Neu bestätigen…", "Confirm again…"), Act::Confirm));
                        }
                        buttons.push((t("Wechseln…", "Change…"), Act::AskChange));
                    }
                    (Step::Change, _) => buttons.push((t("Wechseln…", "Change…"), Act::Change)),
                    (Step::Done(_), _) => {}
                }
                buttons.push((close_text, if matches!(self.step, Step::Change) { Act::Back } else { Act::Close }));
                let last = buttons.len() - 1;
                let specs: Vec<_> = buttons.iter().enumerate().map(|(i, b)| -> (&dyn frameject::icon::Icon, &str, bool) { (if i == last { if b.0 == t("Schließen", "Close") { &Glyph::Exit } else { &Glyph::Cancel } } else { &Glyph::Save }, b.0, true) }).collect();
                for (r, b) in ui_util::button_group(ui, &specs).iter().zip(&buttons) {
                    if r.clicked() {
                        act = Some(b.1);
                    }
                }
            });
        });
        match act {
            None => {}
            Some(Act::SetUp) => self.set_up(app),
            Some(Act::AskChange) => {
                self.refresh(app);
                self.note = None;
                self.error = None;
                self.step = Step::Change;
            }
            Some(Act::Change) => self.change(app),
            Some(Act::Confirm) => self.confirm(app),
            Some(Act::Back) => {
                self.error = None;
                self.step = Step::Info;
            }
            Some(Act::Close) => return false,
        }
        open
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=escrow`): der Dialog, solange kein Notfallschlüssel eingerichtet ist.
pub fn demo(app: &mut App) {
    open(app);
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=escrowset`): Notfallschlüssel in der Demo eingerichtet (die Datei
/// wird nirgends abgelegt), der Dialog mit Fingerabdruck. Nur für Administratoren.
pub fn demo_set(app: &mut App) {
    if !crate::dialogs::users::can_manage_users(app) {
        return;
    }
    if let Some(ops) = app.db.file() {
        let _ = ops.set_escrow(&new_escrow_file(), None);
    }
    open(app);
}
