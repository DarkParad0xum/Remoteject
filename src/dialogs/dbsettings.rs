//! Optionen > Datenbank-Einstellungen: was für alle in der geöffneten Datenbank gilt, dazu die Wartung. Aufbau und
//! Was nur für diesen PC oder das eigene Konto gilt, steht in `options`.

use crate::app::{App, DialogView};
use crate::dbreg::{DESCRIPTION_KEY, POLICY_LOGIN_KEY, POLICY_REVEAL_KEY, REMOTE_HELP_KEY, REMOTE_HELP_SECS_KEY, UPDATES_KEY};
use crate::dialogs::options::{field, hint, secs_row, Sheet};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::model::*;
use crate::ui_util;
use egui::{vec2, Ui};
use frameject::settings::{self as frame, Button};
use std::collections::HashMap;

/// Seiten in der Reihenfolge des Baums (wie `PAGES`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    General,
    Encryption,
    Policy,
    Bin,
    HyperV,
    RemoteHelp,
    Updates,
    Maintenance,
}

const PAGES: [(Page, Glyph, &str, &str); 8] = [
    (Page::General, Glyph::Database, "Allgemein", "General"),
    (Page::Encryption, Glyph::Lock, "Verschlüsselung", "Encryption"),
    (Page::Policy, Glyph::Certificate, "Richtlinie", "Policy"),
    (Page::Bin, Glyph::Trash, "Papierkorb", "Recycle bin"),
    (Page::HyperV, Glyph::Server, "Hyper-V", "Hyper-V"),
    (Page::RemoteHelp, Glyph::RemoteHelp, "Remotehilfe", "Remote help"),
    (Page::Updates, Glyph::Refresh, "Update-Dienst", "Update service"),
    (Page::Maintenance, Glyph::Wrench, "Wartung", "Maintenance"),
];

/// Was Bearbeiter und Leser in dieser Datenbank dürfen, für Administratoren gilt es nicht. Steht in der
/// Datenbank, fehlt ein Wert, ist es erlaubt.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Policy {
    /// Bearbeiter sehen gespeicherte Kennwörter (Leser nie)
    pub reveal: bool,
    /// Eigenes Kennwort, Schlüsseldatei und OTP ändern
    pub own_login: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Policy { reveal: true, own_login: true }
    }
}

impl Policy {
    pub fn of(s: &HashMap<String, String>) -> Policy {
        let allowed = |k: &str| s.get(k).is_none_or(|v| v != "0");
        Policy { reveal: allowed(POLICY_REVEAL_KEY), own_login: allowed(POLICY_LOGIN_KEY) }
    }
}

/// Update-Dienst eingeschaltet (ab Werk an)?
pub fn updates_on(s: &HashMap<String, String>) -> bool {
    s.get(UPDATES_KEY).is_none_or(|v| v != "0")
}

#[derive(Clone, PartialEq, Debug)]
struct Values {
    name: String,
    description: String,
    policy: Policy,
    updates: bool,
    /// OUs der Remotehilfe
    help_ou: String,
    /// Abstand in Sekunden, in dem sie die Computer neu fragt
    help_secs: u32,
    hyperv: (bool, u32, bool, u32),
}

impl Values {
    fn load(app: &App) -> Values {
        let s = app.db.file().map(|f| f.db_settings()).unwrap_or_default();
        let r: RdpConfig = app.db.get_config(Protocol::Rdp);
        Values {
            name: app.db_name(),
            description: s.get(DESCRIPTION_KEY).cloned().unwrap_or_default(),
            policy: Policy::of(&s),
            updates: updates_on(&s),
            help_ou: s.get(REMOTE_HELP_KEY).cloned().unwrap_or_default(),
            help_secs: crate::remotehelp::every(s.get(REMOTE_HELP_SECS_KEY)),
            hyperv: (r.hyperv_auto_refresh, r.hyperv_refresh_secs, r.hyperv_host_resources, r.hyperv_resources_secs),
        }
    }
}

/// "OUs prüfen": gefundene Computer und welche OU nicht lesbar war
type OuCheck = (usize, Option<String>);

struct DbSettingsDlg {
    page: usize,
    search: String,
    now: Values,
    /// Stand beim Öffnen oder letzten Anwenden: geschrieben wird nur, was hier geändert wurde
    before: Values,
    users: usize,
    /// Läuft gerade "OUs prüfen", und was dabei herauskam
    ou_test: Option<std::sync::mpsc::Receiver<Result<OuCheck, String>>>,
    ou_result: Option<Result<OuCheck, String>>,
}

fn new_dlg(app: &App, page: Page) -> DbSettingsDlg {
    let now = Values::load(app);
    DbSettingsDlg { page: page as usize, search: String::new(), before: now.clone(), now, users: app.db.file().map_or(0, |f| f.users().len()), ou_test: None, ou_result: None }
}

pub fn open(app: &mut App) {
    // Testschalter für Bildschirmfotos: REMOTEJECT_OPTIONS_TAB=0..7
    let page = std::env::var("REMOTEJECT_OPTIONS_TAB").ok().and_then(|v| v.parse::<usize>().ok()).and_then(|i| PAGES.get(i)).map_or(Page::General, |p| p.0);
    open_page(app, page);
}

pub fn open_page(app: &mut App, page: Page) {
    if app.db.file().is_some() {
        let dlg = new_dlg(app, page);
        app.open_dialog(Box::new(dlg));
    }
}

const SIZE_KEY: &str = "DbSettingsSize";
const TREE_KEY: &str = "DbSettingsTree";

fn paths() -> Vec<String> {
    PAGES.iter().map(|(_, _, de, en)| t(de, en).to_string()).collect()
}

impl DialogView for DbSettingsDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut open = true;
        let mut button = None;
        let mut page = self.page;
        let mut search = std::mem::take(&mut self.search);
        let title = tf("Datenbank-Einstellungen: {}", "Database settings: {}", &[&self.before.name]);
        let win = ui_util::SizedWindow { id: "dbsettings_dlg", key: SIZE_KEY, icon: Glyph::Database, title: &title, size: vec2(860.0, 520.0), min: vec2(520.0, 340.0) };
        win.show(ctx, app, &mut open, |ui, size, app| {
            let top = ui.memory(|m| m.top_modal_layer()).is_none_or(|l| l == ui.layer_id());
            let key = top && ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::S));
            let mut width = ui_util::tree_width(app, TREE_KEY);
            let pages: Vec<frame::Page> = PAGES.iter().map(|(_, icon, de, en)| frame::Page { title: t(de, en), icon, child: false }).collect();
            button = frame::show(ui, size, &mut width, &pages, &mut page, Some(&mut search), |_| {}, |ui, shown| {
                let mut s = Sheet::with(shown, paths());
                self.content(ui, &mut s, app);
                if !s.found {
                    frame::nothing_found(ui);
                }
            });
            ui_util::keep_tree_width(app, TREE_KEY, width);
            button = button.or(key.then_some(Button::Ok));
        });
        (self.page, self.search) = (page, search);
        let saved = !matches!(button, Some(Button::Ok | Button::Apply)) || self.save(app);
        // Zu mit Ok, Abbrechen und dem Kreuz. Ging beim Speichern etwas schief, bleibt das Fenster offen
        open && !matches!(button, Some(Button::Cancel)) && !(saved && button == Some(Button::Ok)) && app.db.file().is_some()
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

/// Eine Angabe zum Ansehen.
fn fact(ui: &mut Ui, s: &mut Sheet, label: &str, value: &str) {
    if s.row(ui, label) {
        field(ui, label, |ui| {
            ui.add(egui::Label::new(value).wrap());
        });
    }
}

impl DbSettingsDlg {
    /// Alle Seiten in der Reihenfolge des Baums.
    fn content(&mut self, ui: &mut Ui, s: &mut Sheet, app: &mut App) {
        let admin = app.is_admin();
        if let Some(r) = self.ou_test.as_ref().and_then(|rx| match rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            r => Some(r.unwrap_or_else(|_| Err(t("Die Abfrage ist abgebrochen.", "The query was aborted.").into()))),
        }) {
            (self.ou_test, self.ou_result) = (None, Some(r));
        }
        let v = &mut self.now;
        if !admin {
            hint(ui, if app.read_only() { t("Die Datenbank ist gerade nur lesbar.", "The database is read-only at the moment.") } else { t("Ändern darf diese Einstellungen nur ein Administrator.", "Only an administrator may change these settings.") });
        }

        s.at(Page::General as usize, None);
        s.section(t("Angaben", "Details"), None);
        let label = t("Name", "Name");
        if s.row(ui, label) {
            field(ui, label, |ui| {
                ui.add_enabled(admin, egui::TextEdit::singleline(&mut v.name).desired_width(f32::INFINITY));
            });
        }
        let label = t("Beschreibung", "Description");
        if s.row(ui, label) {
            field(ui, label, |ui| {
                ui.add_enabled(admin, egui::TextEdit::multiline(&mut v.description).desired_rows(4).desired_width(f32::INFINITY));
            });
        }
        s.section(t("Datenbank", "Database"), None);
        fact(ui, s, t("Speicherort", "Location"), &app.db.location());
        let (folders, conns) = (app.folders.iter().filter(|f| !f.deleted && !same_id(&f.id, ROOT_FOLDER)).count(), app.conns.iter().filter(|c| !c.deleted).count());
        fact(ui, s, t("Inhalt", "Contents"), &tf("{} Ordner, {} Verbindungen, {} Benutzer", "{} folders, {} connections, {} users", &[&folders.to_string(), &conns.to_string(), &self.users.to_string()]));

        s.at(Page::Encryption as usize, None);
        s.section(t("Verfahren", "Methods"), None);
        fact(ui, s, t("Inhalte", "Contents"), t("AES-256-GCM (256-Bit-Schlüssel, authentifiziert)", "AES-256-GCM (256-bit key, authenticated)"));
        fact(ui, s, t("Geschützte Ordner", "Protected folders"), t("eigener Schlüssel je Ordner, Zustellung per X25519", "separate key per folder, delivered with X25519"));
        fact(ui, s, t("Protokoll", "Changelog"), t("Hash-Kette (SHA-256) mit Ed25519-Signatur je Benutzer", "Hash chain (SHA-256) with an Ed25519 signature per user"));
        if s.row(ui, t("Verschlüsselung fest gewählt", "encryption fixed")) {
            hint(ui, t("Fest gewählt, damit alle im Team kompatibel bleiben.", "Fixed, so that everyone in the team stays compatible."));
        }
        s.section(t("Kennwörter der Benutzer", "User passwords"), None);
        fact(ui, s, t("Ableitung", "Derivation"), t("Argon2id, 64 MiB, 3 Durchläufe, 2 Threads", "Argon2id, 64 MiB, 3 iterations, 2 threads"));

        s.at(Page::Policy as usize, None);
        s.section(t("Was Bearbeiter und Leser dürfen", "What editors and readers may do"), None);
        let label = t("Bearbeiter sehen gespeicherte Kennwörter", "Editors see stored passwords");
        if s.row(ui, label) {
            ui.add_enabled(admin, egui::Checkbox::new(&mut v.policy.reveal, label));
            hint(ui, t(
                "Aus heißt: verbinden und neue Kennwörter eintragen geht weiter, anzeigen nicht. Auch externe Anwendungen und Befehlszeilen bekommen dann keins. Für Leser gilt das immer.",
                "Off means: connecting and entering new passwords still works, showing them does not. External applications and command lines do not get them either. This always applies to readers.",
            ));
            ui.add_space(4.0);
        }
        let label = t("Eigenes Kennwort, Schlüsseldatei und OTP ändern", "Change their own password, key file and OTP");
        if s.row(ui, label) {
            ui.add_enabled(admin, egui::Checkbox::new(&mut v.policy.own_login, label));
            hint(ui, t("Was bei der Anmeldung verlangt wird, geht immer.", "Whatever is required at sign-in always works."));
        }
        if s.row(ui, t("Administratoren Richtlinie Protokoll", "administrators policy log")) {
            ui.add_space(4.0);
            hint(ui, t(
                "Administratoren dürfen immer alles, im persönlichen Bereich gilt die Richtlinie nicht. Jede Änderung steht im Änderungsprotokoll. Ältere Programme kennen die Richtlinie noch nicht.",
                "Administrators may always do everything, the policy does not apply in the personal area. Every change is in the changelog. Older programs do not know the policy yet.",
            ));
        }

        s.at(Page::Bin as usize, None);
        s.section(t("Gelöschte Einträge", "Deleted entries"), None);
        if s.row(ui, t("Papierkorb leeren", "Empty recycle bin")) {
            let n = app.folders.iter().filter(|f| f.deleted && app.can_edit_in(&f.id)).count() + app.conns.iter().filter(|c| c.deleted && app.can_edit_in(&c.parent)).count();
            ui.horizontal(|ui| {
                if ui_util::icon_button(ui, Glyph::Trash, t("Papierkorb leeren...", "Empty recycle bin..."), crate::mainui::may_tidy(app)).clicked() {
                    crate::mainui::clean_db(app);
                }
                ui.label(tf("{} Einträge im Papierkorb", "{} entries in the recycle bin", &[&n.to_string()]));
            });
            hint(ui, t(
                "Entfernt Gelöschtes endgültig, dazu Anmeldedaten und Einstellungen, die keine Verbindung mehr benutzt. Zurückholen geht unter Bearbeiten > Einträge wiederherstellen.",
                "Removes deleted items permanently, along with credentials and settings that no connection uses any more. Bring items back under Edit > Restore entries.",
            ));
        }

        s.at(Page::HyperV as usize, None);
        s.section(t("Hyper-V-Übersicht", "Hyper-V overview"), None);
        let label = t("VM Übersicht automatisch aktualisieren", "Refresh VM overview automatically");
        if s.row(ui, label) {
            ui.add_enabled_ui(admin, |ui| secs_row(ui, &mut v.hyperv.0, &mut v.hyperv.1, label));
        }
        let label = t("Host-Ressourcen anzeigen", "Show host resources");
        if s.row(ui, label) {
            ui.add_enabled_ui(admin, |ui| secs_row(ui, &mut v.hyperv.2, &mut v.hyperv.3, label));
        }

        s.at(Page::RemoteHelp as usize, None);
        s.section(t("Computer aus dem Active Directory", "Computers from Active Directory"), None);
        let label = t("OUs mit den Computern", "OUs with the computers");
        if s.row(ui, label) {
            field(ui, label, |ui| {
                if ui.add_enabled(admin, egui::TextEdit::multiline(&mut v.help_ou).hint_text("OU=Clients,OU=Computer,DC=firma,DC=local, OU=Laptops,OU=Computer,DC=firma,DC=local").desired_rows(4).desired_width(f32::INFINITY)).changed() {
                    // Ein laufender Test gehört zum alten Wert
                    (self.ou_test, self.ou_result) = (None, None);
                }
            });
            ui.horizontal(|ui| {
                let ou = crate::remotehelp::ad::clean(&v.help_ou);
                if ui_util::icon_button(ui, Glyph::Search, t("OUs prüfen", "Check OUs"), self.ou_test.is_none() && !ou.is_empty()).clicked() {
                    self.ou_result = None;
                    let account = app.prefs.remotehelp.clone().unwrap_or_default();
                    self.ou_test = Some(crate::plugins::spawn(ui.ctx(), move || crate::remotehelp::ad::list(&ou, &account).map(|l| (l.pcs.len(), l.note)).map_err(|e| e.text)));
                }
                match &self.ou_result {
                    _ if self.ou_test.is_some() => {
                        ui.spinner();
                    }
                    Some(Ok((n, note))) => {
                        ui.vertical(|ui| {
                            ui.label(tf("{} aktive Windows-Computer gefunden", "{} active Windows computers found", &[&n.to_string()]));
                            if let Some(e) = note {
                                ui.add(egui::Label::new(egui::RichText::new(e).color(app.pal.danger)).wrap());
                            }
                        });
                    }
                    Some(Err(e)) => {
                        ui.add(egui::Label::new(egui::RichText::new(e).color(app.pal.danger)).wrap());
                    }
                    None => {}
                }
            });
            ui.add_space(4.0);
            hint(ui, t(
                "Mehrere OUs mit Komma oder je Zeile eine. Die Computer darunter stehen dann als eigener Abschnitt im Verbindungsbaum, die OUs als Ordner. Jeder blendet ihn für sich ein: Ansicht > Remotehilfe > Anzeigen. Gelesen wird mit der Windows-Anmeldung. Ist ein PC nicht in der Domäne, trägt man dort unter Einstellungen > Programme > Remotehilfe sein AD-Konto ein. Im AD ändert sich nichts.",
                "Several OUs separated by commas or one per line. The computers below them then appear as a section of their own in the connection tree, with the OUs as folders. Everyone shows it for themselves: View > Remote help > Show. It is read with the Windows sign-in. If a PC is not in the domain, enter your AD account there under Settings > Programs > Remote help. Nothing is changed in AD.",
            ));
            ui.add_space(4.0);
            hint(ui, t(
                "Doppelklick bietet die Remoteunterstützung von Windows an. Dafür muss eine Gruppenrichtlinie auf den Computern das Anbieten erlauben und die Helfer nennen. Wer angemeldet ist, sieht nur, wer auf dem Computer die Sitzungen abfragen darf.",
                "Double click offers Windows Remote Assistance. A group policy on the computers must allow offering it and name the helpers. Who is signed in is only visible to accounts that may query the sessions on the computer.",
            ));
        }
        let label = t("Computer neu fragen alle", "Ask the computers again every");
        if s.row(ui, label) {
            ui.add_space(6.0);
            field(ui, label, |ui| {
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(admin, |ui| ui.add_sized([60.0, 20.0], egui::DragValue::new(&mut v.help_secs).range(crate::remotehelp::EVERY_RANGE).speed(1.0)));
                    ui.label(t("Sekunden", "seconds"));
                });
            });
            hint(ui, t(
                "Gilt für alle: So oft fragt jedes Remoteject die Computer in aufgeklappten Ordnern, ob sie laufen und wer angemeldet ist (30 bis 3600). Ein Doppelklick fragt den Computer immer frisch.",
                "Applies to everyone: how often each Remoteject asks the computers in expanded folders whether they are running and who is signed in (30 to 3600). A double click always asks the computer afresh.",
            ));
        }

        s.at(Page::Updates as usize, None);
        s.section(t("Remoteject-Server", "Remoteject server"), None);
        let label = t("Programme holen Updates vom Remoteject-Server", "Programs get updates from the Remoteject server");
        if s.row(ui, label) {
            ui.add_enabled(admin, egui::Checkbox::new(&mut v.updates, label));
            hint(ui, t(
                "Gilt für alle, die diese Datenbank vom Server öffnen. Angeboten wird die Version, die dem Server beiliegt, Zugang zu den Releases braucht der PC dafür nicht. Aus heißt: niemand mit dieser Datenbank bekommt Updates angeboten, auch nicht aus den Releases.",
                "Applies to everyone who opens this database from the server. The version shipped with the server is offered, the PC does not need access to the releases for this. Off means: nobody with this database is offered updates, not from the releases either.",
            ));
            ui.add_space(4.0);
            hint(ui, t("Updates sind vom Herausgeber signiert, ein fremder Server kann keine eigene Programmdatei unterschieben.", "Updates are signed by the publisher, a foreign server cannot slip in its own program file."));
            if app.db.remote().is_none() {
                ui.add_space(4.0);
                hint(ui, t("Diese Datenbank liegt nicht auf einem Server, die Einstellung wirkt erst nach einem Umzug dorthin.", "This database is not on a server, the setting takes effect once it is moved there."));
            }
        }

        s.at(Page::Maintenance as usize, None);
        s.section(t("Prüfen", "Check"), None);
        if s.row(ui, t("Datenbank prüfen", "Check database")) {
            if ui_util::icon_button(ui, Glyph::Shield, t("Datenbank prüfen...", "Check database..."), true).clicked() {
                crate::dialogs::dbtool::open(app);
            }
            hint(ui, t("Prüft die Datei, die Zuordnungen darin und die Signaturen im Änderungsprotokoll. Geändert wird dabei nichts.", "Checks the file, the references in it and the signatures in the changelog. Nothing is changed."));
        }
    }

    /// Schreibt nur, was hier geändert wurde. `false`: etwas ging schief, die Meldung steht schon da.
    fn save(&mut self, app: &mut App) -> bool {
        if !app.is_admin() {
            return true;
        }
        let (now, old) = (self.now.clone(), self.before.clone());
        let mut ok = true;
        if now.name.trim() != old.name && !now.name.trim().is_empty() {
            ok = app.rename_db(&now.name);
        }
        let flag = |on: bool| if on { "1" } else { "0" }.to_string();
        let mut changes = Vec::new();
        if now.description.trim() != old.description {
            changes.push((DESCRIPTION_KEY, now.description.trim().to_string()));
        }
        if now.policy.reveal != old.policy.reveal {
            changes.push((POLICY_REVEAL_KEY, flag(now.policy.reveal)));
        }
        if now.policy.own_login != old.policy.own_login {
            changes.push((POLICY_LOGIN_KEY, flag(now.policy.own_login)));
        }
        let ou = crate::remotehelp::ad::clean(&now.help_ou);
        if ou != old.help_ou {
            changes.push((REMOTE_HELP_KEY, ou.clone()));
        }
        if now.help_secs != old.help_secs {
            changes.push((REMOTE_HELP_SECS_KEY, now.help_secs.to_string()));
        }
        if now.updates != old.updates {
            changes.push((UPDATES_KEY, flag(now.updates)));
        }
        if ok && !changes.is_empty() {
            let r = app.db.file().map_or(Ok(()), |f| f.set_db_settings(&changes));
            ok = app.store_err(r);
        }
        if ok && now.hyperv != old.hyperv {
            // Auf den heutigen Stand setzen, den inzwischen jemand anders geändert haben kann
            let c: RdpConfig = app.db.get_config(Protocol::Rdp);
            let (hyperv_auto_refresh, hyperv_refresh_secs, hyperv_host_resources, hyperv_resources_secs) = now.hyperv;
            let r = app.db.set_config(Protocol::Rdp, &RdpConfig { hyperv_auto_refresh, hyperv_refresh_secs, hyperv_host_resources, hyperv_resources_secs, ..c });
            ok = app.store_err(r);
        }
        if ok {
            // Zum ersten Mal eingetragen: gleich zeigen
            if old.help_ou.is_empty() && !ou.is_empty() {
                app.set_cfg_bool("ShowRemoteHelp", true);
            }
            app.reload_policy();
            self.before = Values::load(app);
            self.now = self.before.clone();
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::demo_app;
    use frameject::settings::Shown;

    fn labels(dlg: &mut DbSettingsDlg, app: &mut App, shown: Shown) -> (bool, Vec<(String, bool)>) {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        ctx.set_fonts(frameject::fonts::font_definitions());
        crate::theme::apply(&ctx, &app.pal, crate::theme::ThemeMode::Light);
        let mut found = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(700.0, 1600.0))), ..Default::default() }, |ui| {
            let mut s = Sheet::with(shown, paths());
            dlg.content(ui, &mut s, app);
            found = s.found;
        });
        out.textures_delta.clear();
        let nodes = out.platform_output.accesskit_update.map(|u| u.nodes).unwrap_or_default();
        (found, nodes.iter().filter_map(|(_, n)| Some((n.label().or(n.value())?.to_string(), n.is_disabled()))).collect())
    }

    /// Jede Seite zeigt etwas, die Suche geht über alle, Zeichnen ändert nichts. Bearbeiter sehen alles gesperrt.
    #[test]
    fn pages_search_and_rights() {
        for (user, admin) in [(None, true), (Some("bearbeiter"), false), (Some("leser"), false)] {
            let (_g, mut app) = demo_app("dbset-seiten", user);
            let mut dlg = new_dlg(&app, Page::General);
            for p in PAGES {
                assert!(labels(&mut dlg, &mut app, Shown::Page(p.0 as usize)).0, "{:?}", p.0);
            }
            assert!(labels(&mut dlg, &mut app, Shown::Search("papierkorb")).0 && !labels(&mut dlg, &mut app, Shown::Search("gibtsnicht")).0);
            let (_, all) = labels(&mut dlg, &mut app, Shown::Search("bearbeiter sehen"));
            let reveal = t("Bearbeiter sehen gespeicherte Kennwörter", "Editors see stored passwords");
            assert!(all.iter().any(|(l, off)| l == reveal && *off != admin), "{user:?} {all:?}");
            assert_eq!(dlg.now, dlg.before);
            if !admin {
                dlg.now.policy.reveal = false;
                dlg.now.name = "Fremd".into();
                assert!(dlg.save(&mut app));
                assert_eq!(Values::load(&app), dlg.before);
            }
        }
    }

    /// Gespeichert wird nur Geändertes, in einem Protokolleintrag, und es gilt sofort.
    #[test]
    fn save_writes_changes_only() {
        let (_g, mut app) = demo_app("dbset-speichern", None);
        let count = |app: &App| app.db.file().unwrap().audit_log().unwrap().entries.len();
        let mut dlg = new_dlg(&app, Page::Policy);
        let n = count(&app);
        assert!(dlg.save(&mut app));
        assert_eq!(count(&app), n, "nichts geändert");
        // Inzwischen von jemand anders gesetzt: bleibt stehen
        app.db.file().unwrap().set_db_settings(&[(POLICY_LOGIN_KEY, "0".into())]).unwrap();
        dlg.now.policy.reveal = false;
        dlg.now.description = " Technik ".into();
        assert!(dlg.now.updates, "ab Werk an");
        dlg.now.updates = false;
        dlg.now.help_ou = " LDAP://OU=PCs,DC=firma,DC=test, OU=Laptops,DC=firma,DC=test ".into();
        assert_eq!(dlg.now.help_secs, 60, "ab Werk");
        dlg.now.help_secs = 90;
        assert!(app.remotehelp_ou.is_empty() && !app.cfg_bool("ShowRemoteHelp"));
        dlg.now.name = "Umbenannt".into();
        dlg.now.hyperv.1 = 77;
        assert!(dlg.save(&mut app));
        assert_eq!(app.policy, Policy { reveal: false, own_login: false });
        assert_eq!((app.remotehelp_ou.as_str(), app.cfg_bool("ShowRemoteHelp")), ("OU=PCs,DC=firma,DC=test\nOU=Laptops,DC=firma,DC=test", true));
        assert_eq!((app.remotehelp_secs, dlg.before.help_secs), (90, 90));
        assert_eq!((app.db_name().as_str(), dlg.before.description.as_str(), dlg.before.hyperv.1), ("Umbenannt", "Technik", 77));
        assert_eq!(app.db.file().unwrap().db_settings().get(crate::dbreg::NAME_KEY).map(String::as_str), Some("Umbenannt"));
        let log = app.db.file().unwrap().audit_log().unwrap();
        assert!(log.entries.iter().any(|e| e.action == "Datenbank-Einstellungen geändert" && e.details.as_deref() == Some("Beschreibung; Kennwörter ansehen gesperrt; OUs der Remotehilfe; Remotehilfe fragt alle 90 Sekunden; Update-Dienst aus")));
    }

    /// Ohne das Recht sieht ein Bearbeiter keine Kennwörter und ändert seine Anmeldung nicht, Administratoren schon.
    /// Im eigenen persönlichen Bereich gilt die Richtlinie nicht.
    #[test]
    fn policy_is_enforced() {
        let (_g, mut app) = demo_app("dbset-richtlinie", None);
        app.db.file().unwrap().set_db_settings(&[(POLICY_REVEAL_KEY, "0".into()), (POLICY_LOGIN_KEY, "0".into())]).unwrap();
        app.reload_all();
        assert!(app.may_reveal_in(ROOT_FOLDER) && app.login_blocked().is_none(), "Administrator");
        app.db.file().unwrap().set_db_settings(&[(POLICY_REVEAL_KEY, "0".into())]).unwrap();
        drop(app);
        drop(_g);
        let (_g, mut app) = demo_app("dbset-richtlinie2", Some("bearbeiter"));
        assert!(app.may_reveal_in(ROOT_FOLDER) && app.login_blocked().is_none(), "ab Werk erlaubt");
        assert!(app.db.file().unwrap().set_db_settings(&[(POLICY_REVEAL_KEY, "0".into())]).is_err(), "nur Administratoren");
        app.policy = Policy { reveal: false, own_login: false };
        assert!(!app.may_reveal_in(ROOT_FOLDER) && app.can_edit() && app.login_blocked().is_some());
        crate::dialogs::accounts::open_change_password(&mut app);
        crate::dialogs::accounts::open_security(&mut app);
        assert!(app.new_dialogs.is_empty());
        app.personal = Some(ROOT_FOLDER.into());
        assert!(app.may_reveal_in(ROOT_FOLDER), "eigener Bereich");
    }
}
