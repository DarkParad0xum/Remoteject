//! Sicherheit > Datenbankschlüssel erneuern: ein neuer Schlüssel für alles Gemeinsame (nur
//! Administratoren). Dieselbe Rückfrage steht im Angebot in der "Benutzerverwaltung" nach dem
//! Sperren oder Entfernen eines Kontos (`dialogs::accounts`).
use crate::app::{App, DialogView};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use egui::{vec2, RichText};

/// Was das Erneuern bedeutet, für die Rückfrage im Menü und im Angebot.
pub fn confirm_text() -> String {
    t(
        "Remoteject erzeugt einen neuen Schlüssel für alles Gemeinsame und verschlüsselt es damit neu. Geschützte Ordner und persönliche Bereiche behalten ihre eigenen Schlüssel.\n\n\
         Aktive und pausierte Konten übernehmen den neuen Schlüssel von selbst, niemand muss sich neu anmelden. Gesperrte Konten verlieren den Zugang ganz, vor dem Aktivieren erst das Kennwort zurücksetzen.\n\n\
         Was jemand schon kopiert hat, bleibt für ihn lesbar. Kennwörter, die darin standen, an den Systemen selbst ändern.\n\n\
         Alle PCs brauchen dafür diese Version von Remoteject.",
        "Remoteject creates a new key for everything shared and encrypts it again with it. Protected folders and personal areas keep their own keys.\n\n\
         Active and paused accounts take over the new key by themselves, nobody has to sign in again. Blocked accounts lose access completely, before activating one again reset its password first.\n\n\
         What someone has already copied stays readable for them. Change passwords that were stored in it on the systems themselves.\n\n\
         All PCs need this version of Remoteject for it.",
    )
    .to_string()
}

/// Erneuern und die Meldung bilden: die Zahlen aus dem Bericht, dazu je Ordner, dessen Schlüssel
/// noch offen ist, eine Zeile mit Grund.
pub fn run(app: &mut App) -> Result<String, String> {
    let report = app.db.file().ok_or_else(|| t("Keine Datenbank geöffnet.", "No database open.").to_string())?.rotate_db_key()?;
    // Die Einträge sind neu versiegelt, was im Speicher steht, stammt aus dem alten Stand
    app.reload_all();
    let (d, l) = (report.delivered, report.locked);
    let delivered = if d == 1 { t("Konto", "account") } else { t("Konten", "accounts") };
    let locked = if l == 1 { t("gesperrtes Konto", "blocked account") } else { t("gesperrte Konten", "blocked accounts") };
    let mut msg = tf(
        "Neuer Datenbankschlüssel: {} Einträge neu verschlüsselt, an {} {} zugestellt, {} {} ohne Zugang.",
        "New database key: {} entries encrypted again, delivered to {} {}, {} {} without access.",
        &[&report.resealed.to_string(), &d.to_string(), delivered, &l.to_string(), locked],
    );
    for reason in &report.pending {
        msg.push('\n');
        msg.push_str(reason);
    }
    Ok(msg)
}

/// Sicherheit > "Datenbankschlüssel erneuern…", nur für Administratoren (sonst passiert nichts).
pub fn open(app: &mut App) {
    if crate::dialogs::users::can_manage_users(app) {
        app.open_dialog(Box::new(RekeyDbDialog::default()));
    }
}

/// Rückfrage mit Text und "Jetzt erneuern", danach das Ergebnis im selben Fenster.
#[derive(Default)]
pub struct RekeyDbDialog {
    result: Option<Result<String, String>>,
}

impl DialogView for RekeyDbDialog {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if !crate::dialogs::users::can_manage_users(app) {
            return false;
        }
        let pal = app.pal;
        let title = t("Datenbankschlüssel erneuern", "Renew database key");
        let mut open = true;
        let mut go = false;
        let mut close = false;
        let win = egui::Window::new(title)
            .id(egui::Id::unique("rekey-db-dlg"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(520.0)
            .max_width(520.0);
        crate::ui_util::titled(ctx, win, Glyph::Key, title, Some(&mut open), |ui| {
            ui.set_width(ui.available_width());
            match &self.result {
                None => {
                    ui.add(egui::Label::new(confirm_text()).wrap());
                }
                Some(Ok(m)) => {
                    ui.add(egui::Label::new(m.as_str()).wrap());
                }
                Some(Err(e)) => {
                    ui.add(egui::Label::new(RichText::new(e.as_str()).color(pal.danger)).wrap());
                }
            }
            ui.add_space(8.0);
            ui.separator();
            // Feste Höhe: sonst nimmt die Zeile die ganze freie Höhe des Fensters
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.result.is_some() {
                    if crate::ui_util::icon_button(ui, Glyph::Exit, t("Schließen", "Close"), true).clicked() {
                        close = true;
                    }
                } else {
                    let (r, c) = crate::ui_util::main_and_cancel(ui, t("Jetzt erneuern", "Renew now"), true, t("Abbrechen", "Cancel"));
                    if c.clicked() {
                        close = true;
                    }
                    if r.clicked() {
                        go = true;
                    }
                }
            });
        });
        if go {
            self.result = Some(run(app));
        }
        if close {
            return false;
        }
        open
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=rekeydb`): die Rückfrage, wie sie das Menü öffnet.
pub fn demo(app: &mut App) {
    open(app);
}
