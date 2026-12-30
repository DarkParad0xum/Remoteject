//! Optionen > Gruppenanmeldedaten je Verbindungsart,
//! dazu "Verbinden mit > Andere Anmeldedaten...".

use crate::app::{App, DialogView};
use crate::dialogs::groups::{Entry, Groups};
use crate::dialogs::proto_ui;
use crate::i18n::t;
use crate::icons::Glyph;
use crate::model::*;
use crate::ui_util::{self, caption};
use egui::Ui;

/// Optionen > Gruppenanmeldedaten; neue beginnen im Bereich des markierten
/// Ordners.
pub fn open(app: &mut App) {
    let folder = crate::mainui::selected_folder(app);
    open_in(app, &folder);
}

/// Gruppenanmeldedaten, neue beginnen im Bereich des Ordners `folder` (Ordner bearbeiten > Neu).
pub fn open_in(app: &mut App, folder: &str) {
    let d = Groups::<Credential>::new_in(app, folder);
    app.open_dialog(Box::new(d));
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=credentials`): die Gruppenanmeldedaten der ersten Verbindung im
/// Fenster, ohne solche nur das Fenster.
pub fn demo(app: &mut App) {
    let id = app.conns.iter().find(|c| !c.deleted).and_then(|c| app.effective_credential(c)).map(|c| c.id).unwrap_or_default();
    open_selected(app, &id);
}

/// Gruppenanmeldedaten mit diesem Eintrag ausgewählt (unbekannt: nur das Fenster).
pub fn open_selected(app: &mut App, id: &str) {
    let folder = crate::mainui::selected_folder(app);
    let mut d = Groups::<Credential>::new_in(app, &folder);
    d.select(app, Protocol::Rdp, Some(id));
    app.open_dialog(Box::new(d));
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=credentialsscope`): Gruppenanmeldedaten im geschützten Ordner der
/// Demo, der Ordner markiert.
pub fn demo_scope(app: &mut App) {
    let Some(cred) = app.creds.iter().find(|c| c.is_group && app.is_protected(&c.scope)).cloned() else {
        return open(app);
    };
    app.selected = Some(crate::app::Node::Folder(cred.scope.clone()));
    open_selected(app, &cred.id);
}

/// "Verbinden mit > Andere Anmeldedaten..."
pub fn open_connect_as(app: &mut App, conn_id: &str) {
    let Some(c) = app.conn(conn_id).cloned() else { return };
    let mut cred = Credential::new(c.protocol, false);
    cred.name = String::new();
    if let Some(e) = app.effective_credential(&c) {
        cred.username = e.username.clone();
        cred.domain = e.domain.clone();
        // Aus der Seite übernommen: wo die Felder stehen und wie angemeldet wird. SSH-Schlüssel und
        // OTP-Geheimnis gehören dem bisherigen Konto, nicht dem neuen
        cred.extra = CredentialExtra {
            ssh_key: String::new(),
            ssh_key_embedded: false,
            ssh_key_data: String::new(),
            ssh_key_ext: String::new(),
            otp_secret: String::new(),
            ..e.extra.clone()
        };
    }
    app.open_dialog(Box::new(ConnectAs { conn_id: c.id.clone(), conn_name: c.name.clone(), cred, focus: true }));
}

// ---------------------------------------------------------------------------

impl Entry for Credential {
    const WINDOW: &'static str = "group_credentials";
    const SIZE_KEY: &'static str = "GroupCredentialsSize";
    const TREE_KEY: &'static str = "GroupCredentialsTree";
    const GLYPH: Glyph = Glyph::Certificate;
    const WHOLE: bool = true;

    fn title() -> &'static str {
        t("Gruppenanmeldedaten", "Group credentials")
    }
    fn section() -> &'static str {
        t("Anmeldedaten", "Credentials")
    }
    fn fresh(proto: Protocol) -> Self {
        Credential::new(proto, true)
    }
    fn all(app: &App) -> &[Self] {
        &app.creds
    }
    fn id(&self) -> &str {
        &self.id
    }
    fn id_mut(&mut self) -> &mut String {
        &mut self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn name_mut(&mut self) -> &mut String {
        &mut self.name
    }
    fn scope(&self) -> &str {
        &self.scope
    }
    fn scope_mut(&mut self) -> &mut String {
        &mut self.scope
    }
    fn proto(&self) -> Protocol {
        self.protocol
    }
    fn is_group(&self) -> bool {
        self.is_group
    }
    fn in_folder(f: &Folder, id: &str) -> bool {
        f.credentials.iter().any(|s| same_id(s, id))
    }
    fn in_conn(c: &Connection, id: &str) -> bool {
        c.credential.as_deref().is_some_and(|s| same_id(s, id))
    }
    fn store(self, app: &mut App) {
        app.save_cred(self);
    }
    fn remove(app: &mut App, id: &str) {
        app.delete_cred(id);
    }
    fn fields(&mut self, ui: &mut Ui, app: &App, on: bool, place: &str) {
        // Je Eintrag eine eigene Kennung: "Formularfelder erkennen" läuft im Hintergrund,
        // das Ergebnis landete sonst nach einem Wechsel im falschen Eintrag
        let id = format!("group_cred-{}", self.id);
        proto_ui::edit_credential(ui, app, self, on, &id, place);
    }
    fn name_taken() -> &'static str {
        t("Es gibt in diesem Bereich bereits Anmeldedaten mit diesem Namen.", "Credentials with this name already exist in this scope.")
    }
    fn ask_delete() -> (&'static str, &'static str) {
        (t("Anmeldedaten löschen", "Delete credentials"), t("Sollen die Anmeldedaten \"{}\" gelöscht werden?", "Delete the credentials \"{}\"?"))
    }
    fn saved_log() -> (&'static str, &'static str) {
        (t("Gruppenanmeldedaten gespeichert", "Group credentials saved"), "Remoteject.GroupCredentials.Save")
    }
}

// ---------------------------------------------------------------------------

/// Einmalige Anmeldung mit anderen Daten, ohne zu speichern.
struct ConnectAs {
    conn_id: String,
    conn_name: String,
    cred: Credential,
    focus: bool,
}

impl DialogView for ConnectAs {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut open = true;
        let mut go = false;
        let mut cancel = false;
        let proto = self.cred.protocol;
        crate::ui_util::titled(ctx, egui::Window::new(t("Verbinden mit", "Connect as"))
            .id(egui::Id::unique(("connect_as", self.conn_id.as_str())))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .min_width(340.0)
            , Glyph::Users, t("Verbinden mit", "Connect as"), Some(&mut open), |ui| {
                ui.label(egui::RichText::new(&self.conn_name).color(app.pal.label_blue).size(14.0));
                ui.add_space(4.0);
                if proto != Protocol::Vnc {
                    caption(ui, t("Benutzername", "User name"));
                    let r = ui_util::text_full(ui, &mut self.cred.username, true);
                    if self.focus {
                        r.request_focus();
                        self.focus = false;
                    }
                }
                caption(ui, t("Kennwort", "Password"));
                let r = ui_util::password_full(ui, &mut self.cred.password, true);
                if self.focus {
                    r.request_focus();
                    self.focus = false;
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    go = true;
                }
                if proto == Protocol::Rdp {
                    caption(ui, t("Domäne", "Domain"));
                    ui_util::text_full(ui, &mut self.cred.domain, true);
                }
                ui.add_space(8.0);
                ui_util::footer_right(ui, |ui| {
                    if ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), true).clicked() {
                        cancel = true;
                    }
                    if ui_util::icon_button(ui, Glyph::Connect, t("Verbinden", "Connect"), true).clicked() {
                        go = true;
                    }
                });
            });
        if go {
            let mut c = self.cred.clone();
            c.extra.save_password = true;
            app.connect(&self.conn_id, Some(c));
            return false;
        }
        open && !cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Demo-Datenbank wie für Fotos, angemeldet als `user` (`None`: Administrator).
    fn demo(user: Option<&str>) -> (std::sync::MutexGuard<'static, ()>, App) {
        crate::testutil::demo_app("cred", user)
    }

    /// Neue Gruppenanmeldedaten beginnen im Bereich des markierten Ordners und bleiben dort; zur
    /// Wahl stehen die Wurzel und geschützte Ordner, in denen das Konto ändern darf. Namen sind je
    /// Bereich eindeutig. Ein Bearbeiter, der im Ordner nur liest, bekommt nur die Wurzel.
    #[test]
    fn group_credential_scope_choice() {
        let (_g, mut app) = demo(None);
        let rz = crate::testutil::demo_protected(&app).expect("geschützter Ordner der Demo");
        let choices: Vec<String> = app.scope_choices(ROOT_FOLDER).into_iter().map(|c| c.0.to_lowercase()).collect();
        assert_eq!(choices, vec![ROOT_FOLDER.to_lowercase(), rz.id.to_lowercase()]);
        // Markiert ist die Verbindung im Ordner: Bereich A vorbelegt
        let dc = app.conns.iter().find(|c| same_id(&c.parent, &rz.id)).unwrap().id.clone();
        app.selected = Some(crate::app::Node::Conn(dc));
        let mut d = Groups::<Credential>::new_in(&app, &crate::mainui::selected_folder(&app));
        d.start_new();
        assert!(same_id(&d.draft.as_mut().unwrap().scope, &rz.id), "vorbelegt");
        d.draft.as_mut().unwrap().name = "Neu A".into();
        d.draft.as_mut().unwrap().username = "a".into();
        d.save(&mut app).unwrap();
        assert!(!d.dirty() && app.new_dialogs.is_empty(), "gespeichert");
        app.reload_all();
        let saved = app.creds.iter().find(|c| c.name == "Neu A").cloned().expect("gespeichert");
        assert!(saved.is_group && same_id(&saved.scope, &rz.id), "Bereich A: {}", saved.scope);
        // Gleicher Name in der Wurzel geht, ein zweiter im Ordner nicht
        let mut d = Groups::<Credential>::new_in(&app, ROOT_FOLDER);
        d.start_new();
        assert!(same_id(&d.draft.as_mut().unwrap().scope, ROOT_FOLDER));
        d.draft.as_mut().unwrap().name = "RZ-Admin".into();
        d.save(&mut app).unwrap();
        let mut d = Groups::<Credential>::new_in(&app, &rz.id);
        d.start_new();
        d.draft.as_mut().unwrap().name = "rz-admin".into();
        assert!(d.save(&mut app).is_err(), "Name im Bereich doppelt");
        // Gewählt: Wurzel statt Ordner
        let mut d = Groups::<Credential>::new_in(&app, &rz.id);
        d.start_new();
        d.draft.as_mut().unwrap().name = "Neu Wurzel".into();
        d.draft.as_mut().unwrap().scope = ROOT_FOLDER.into();
        d.save(&mut app).unwrap();
        assert!(app.creds.iter().any(|c| c.name == "Neu Wurzel" && same_id(&c.scope, ROOT_FOLDER)));
        // Bereich wechseln, solange der Eintrag außerhalb zugeordnet ist: abgelehnt
        let dom = app.creds.iter().find(|c| c.name == "Domänen-Admin").unwrap().id.clone();
        let mut d = Groups::<Credential>::new_in(&app, ROOT_FOLDER);
        d.select(&app, Protocol::Rdp, Some(&dom));
        d.draft.as_mut().unwrap().scope = rz.id.clone();
        assert!(d.save(&mut app).is_err(), "W11-PC in der Wurzel benutzt sie");
        assert!(app.cred(&dom).is_some_and(|c| same_id(&c.scope, ROOT_FOLDER)));
        drop(app);
        drop(_g);
        // Bearbeiter, im Ordner nur lesend
        let (_g, mut app) = demo(Some("bearbeiter"));
        let rz = crate::testutil::demo_protected(&app).expect("Mitglied sieht den Ordner");
        let choices: Vec<String> = app.scope_choices(ROOT_FOLDER).into_iter().map(|c| c.0.to_lowercase()).collect();
        assert_eq!(choices, vec![ROOT_FOLDER.to_lowercase()]);
        let mut d = Groups::<Credential>::new_in(&app, &rz.id);
        d.start_new();
        assert!(same_id(&d.draft.as_mut().unwrap().scope, ROOT_FOLDER), "nur lesend: Wurzel");
        d.draft.as_mut().unwrap().scope = rz.id.clone();
        d.draft.as_mut().unwrap().name = "Darf nicht".into();
        assert!(d.save(&mut app).is_err(), "im Ordner nur lesen");
        assert!(!app.creds.iter().any(|c| c.name == "Darf nicht"));
    }

    /// Kennwortfelder (Wert, wie ihn die Bedienungshilfe sieht, und ausgegraut) und alle Texte
    /// nach zwei Bildern von `draw`.
    fn secret_inputs(app: &App, mut draw: impl FnMut(&mut egui::Ui, &App)) -> (Vec<(String, bool)>, Vec<String>) {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        // Erweitert-Reiter der RDP-Einstellungen (Gateway)
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique(("gw", "rdp_tab")), 1usize));
        let mut out = None;
        for _ in 0..2 {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 1600.0))), ..Default::default() };
            let mut o = ctx.run_ui(raw, |ui| draw(ui, app));
            o.textures_delta.clear();
            out = Some(o);
        }
        let upd = out.and_then(|o| o.platform_output.accesskit_update).expect("Bedienungshilfe");
        let mut fields = Vec::new();
        let mut texts = Vec::new();
        for (_, n) in &upd.nodes {
            if n.role() == egui::accesskit::Role::PasswordInput {
                fields.push((n.value().unwrap_or_default().to_string(), n.is_disabled()));
            }
            if let Some(l) = n.label().or(n.value()) {
                texts.push(l.to_string());
            }
        }
        (fields, texts)
    }

    /// Bearbeiter ohne das Recht aus der Richtlinie: ein gespeichertes Kennwort bleibt verborgen und unverändert,
    /// eine Eingabe ersetzt es, und nur die ist danach zu sehen.
    #[test]
    fn hidden_password_can_be_replaced() {
        let (_g, mut app) = demo(Some("bearbeiter"));
        app.policy.reveal = false;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        ctx.set_fonts(frameject::fonts::font_definitions());
        crate::theme::apply(&ctx, &app.pal, crate::theme::ThemeMode::Light);
        let mut cred = Credential::new(Protocol::Rdp, true);
        cred.password = "geheim-123".into();
        let frame = |cred: &mut Credential, events: Vec<egui::Event>| {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 500.0))), events, focused: true, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| proto_ui::edit_credential(ui, &app, cred, true, "rdp", ROOT_FOLDER));
            out.textures_delta.clear();
            let nodes = out.platform_output.accesskit_update.unwrap().nodes;
            let n = nodes.into_iter().find(|(_, n)| n.role() == egui::accesskit::Role::PasswordInput).expect("Kennwortfeld").1;
            let b = n.bounds().unwrap();
            (n.value().unwrap_or_default().chars().count(), n.is_disabled(), egui::pos2(b.x0 as f32 + 20.0, ((b.y0 + b.y1) / 2.0) as f32))
        };
        frame(&mut cred, vec![]);
        let (len, off, pos) = frame(&mut cred, vec![]);
        assert_eq!((len, off, cred.password.as_str()), (0, false, "geheim-123"));
        let press = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        for e in [egui::Event::PointerMoved(pos), press(true), press(false)] {
            frame(&mut cred, vec![e]);
        }
        assert_eq!(cred.password, "geheim-123", "Anklicken ändert nichts");
        for c in ["n", "e", "u"] {
            frame(&mut cred, vec![egui::Event::Text(c.into())]);
        }
        assert_eq!(frame(&mut cred, vec![]).0, 3);
        assert_eq!(cred.password, "neu");
        cred.password = "geheim-123".into();
        assert_eq!(frame(&mut cred, vec![]).0, 0, "ein anderer gespeicherter Wert ist wieder verborgen");
    }

    /// Leser-Sperre im Dialog: Kennwort der Zugangsdaten, OTP-Geheimnis und Gateway-Kennwort
    /// stehen für Leser leer und gesperrt da, der aktuelle OTP-Code bleibt sichtbar. Gegenprobe:
    /// Administrator und Bearbeiter sehen die Felder gefüllt (maskiert) und bedienbar.
    #[test]
    fn reader_password_fields_are_empty() {
        let mut rdp = Credential::new(Protocol::Rdp, true);
        rdp.password = "geheim-123".into();
        let mut web = Credential::new(Protocol::Web, true);
        web.password = "web-geheim".into();
        web.extra.otp_secret = "JBSWY3DPEHPK3PXP".into();
        let mut settings = ProtoSettings::default_for(Protocol::Rdp);
        if let ProtoSettings::Rdp(s) = &mut settings {
            s.gateway = GatewayMode::Specified;
            s.gateway_own_creds = true;
            s.gateway_password = "gw-geheim".into();
        }
        let mut vnc = ProtoSettings::Vnc(VncSettings { ssh_tunnel: true, ssh_password: "ssh-geheim-7".into(), ..Default::default() });
        for (user, reveal) in [(None, true), (Some("bearbeiter"), true), (Some("leser"), false)] {
            let (_g, app) = demo(user);
            assert_eq!(app.may_reveal_in(ROOT_FOLDER), reveal, "{user:?}");
            let conn = app.conns.iter().find(|c| !c.deleted).cloned().expect("Demo-Verbindung");
            assert_eq!(app.build_spec(&conn, None).may_reveal, reveal, "Startdaten tragen die Sperre");
            let (mut rdp, mut web, mut settings) = (rdp.clone(), web.clone(), settings.clone());
            let before = vnc.clone();
            let (fields, texts) = secret_inputs(&app, |ui, app| {
                proto_ui::edit_credential(ui, app, &mut rdp, true, "rdp", ROOT_FOLDER);
                proto_ui::edit_credential(ui, app, &mut web, true, "web", ROOT_FOLDER);
                proto_ui::edit_settings(ui, app, &mut settings, true, "gw", ROOT_FOLDER);
                proto_ui::edit_settings(ui, app, &mut vnc, true, "vnc", ROOT_FOLDER);
            });
            assert!(vnc == before, "Anzeigen ändert nichts");
            assert_eq!(fields.len(), 5, "Kennwort RDP, Kennwort Web, OTP-Geheimnis, Gateway, SSH-Tunnel: {fields:?}");
            if reveal {
                let mut lens: Vec<usize> = fields.iter().map(|(v, _)| v.chars().count()).collect();
                lens.sort();
                assert_eq!(lens, vec![9, 10, 10, 12, 16], "{user:?}: {fields:?}");
                assert!(fields.iter().all(|(_, off)| !off), "{user:?}: bedienbar");
            } else {
                assert!(fields.iter().all(|(v, off)| v.is_empty() && *off), "Leser: leer und gesperrt: {fields:?}");
            }
            assert!(texts.iter().all(|t| !t.contains("geheim") && !t.contains("JBSWY3DP")), "{texts:?}");
            assert!(texts.iter().any(|t| t.starts_with(t_code())), "OTP-Code bleibt sichtbar: {texts:?}");
        }
        // Im eigenen persönlichen Bereich sieht auch ein Leser die Felder gefüllt und bedienbar
        let (_g, mut app) = demo(Some("leser"));
        // Den Bereich legt `seed_demo` an
        app.reload_all();
        let area = app.personal.clone().expect("Bereich offen");
        let (mut rdp, mut settings) = (rdp.clone(), settings.clone());
        let (fields, _) = secret_inputs(&app, |ui, app| {
            proto_ui::edit_credential(ui, app, &mut rdp, true, "rdp", &area);
            proto_ui::edit_settings(ui, app, &mut settings, true, "gw", &area);
        });
        assert_eq!(fields.len(), 2, "{fields:?}");
        assert!(fields.iter().all(|(v, off)| !v.is_empty() && !off), "Leser im Bereich: {fields:?}");
    }

    fn t_code() -> &'static str {
        t("Aktueller Code:", "Current code:")
    }
    #[test]
    fn saves_in_background() {
        let (mut app, mut srv, _g) = crate::saving::tests::online();
        crate::saving::tests::dialog_flow(
            &mut app,
            &mut srv,
            false,
            t("Anwenden", "Apply"),
            |app| {
                let mut d = Groups::<Credential>::new_in(app, ROOT_FOLDER);
                d.start_new();
                d.draft.as_mut().unwrap().name = "Gruppe".into();
                Box::new(d)
            },
            |app| app.creds.iter().any(|x| x.is_group && x.name == "Gruppe"),
        );
        // Löschen wartet ebenso wenig
        let go = crate::saving::tests::hold(&app, false);
        crate::app::tests::click_on(&mut app, "Löschen", egui::PointerButton::Primary);
        crate::app::tests::click_on(&mut app, "Ja", egui::PointerButton::Primary);
        assert!(app.saving_busy() && app.creds.iter().any(|x| x.name == "Gruppe"));
        drop(go);
        crate::testutil::settle(&mut app);
        assert!(!app.creds.iter().any(|x| x.name == "Gruppe"));
    }
}
