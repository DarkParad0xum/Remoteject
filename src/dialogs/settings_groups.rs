//! Optionen > Gruppeneinstellungen je Verbindungsart, Fenster in `groups`.

use crate::app::App;
use crate::dialogs::groups::{Entry, Groups};
use crate::dialogs::proto_ui;
use crate::i18n::t;
use crate::icons::Glyph;
use crate::model::*;
use egui::Ui;

/// Optionen > Gruppeneinstellungen; neue beginnen im Bereich des markierten
/// Ordners.
pub fn open(app: &mut App) {
    let folder = crate::mainui::selected_folder(app);
    open_in(app, &folder);
}

/// Gruppeneinstellungen, neue beginnen im Bereich des Ordners `folder` (Ordner bearbeiten > Neu).
pub fn open_in(app: &mut App, folder: &str) {
    let d = Groups::<SettingProfile>::new_in(app, folder);
    app.open_dialog(Box::new(d));
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=groupsettings`): eine Gruppe, die ein Ordner benutzt, ausgewählt.
pub fn demo(app: &mut App) {
    let mut wide = SettingProfile::new(Protocol::Rdp, true);
    wide.name = t("Server im Vollbild", "Servers full screen").into();
    let mut tab = SettingProfile::new(Protocol::Rdp, true);
    tab.name = t("Büro-PCs", "Office PCs").into();
    let mut ssh = SettingProfile::new(Protocol::Putty, true);
    ssh.name = t("Linux-Server", "Linux servers").into();
    let id = tab.id.clone();
    let folders: Vec<Folder> = app.folders.iter().filter(|f| !f.deleted && same_id(&f.parent, ROOT_FOLDER)).take(1).cloned().collect();
    [wide, tab, ssh].into_iter().for_each(|p| {
        app.save_profile(p);
    });
    for mut f in folders {
        f.settings.push(id.clone());
        app.save_folder(f);
    }
    let folder = crate::mainui::selected_folder(app);
    let mut d = Groups::<SettingProfile>::new_in(app, &folder);
    d.select(app, Protocol::Rdp, Some(&id));
    app.open_dialog(Box::new(d));
}

impl Entry for SettingProfile {
    const WINDOW: &'static str = "settings_groups";
    const SIZE_KEY: &'static str = "GroupSettingsSize";
    const TREE_KEY: &'static str = "GroupSettingsTree";
    const GLYPH: Glyph = Glyph::Monitor;
    const WHOLE: bool = false;

    fn title() -> &'static str {
        t("Gruppeneinstellungen", "Group settings")
    }
    fn section() -> &'static str {
        t("Einstellungen", "Settings")
    }
    fn fresh(proto: Protocol) -> Self {
        SettingProfile::new(proto, true)
    }
    fn all(app: &App) -> &[Self] {
        &app.profiles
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
        f.settings.iter().any(|s| same_id(s, id))
    }
    fn in_conn(c: &Connection, id: &str) -> bool {
        c.setting.as_deref().is_some_and(|s| same_id(s, id))
    }
    fn store(self, app: &mut App) {
        app.save_profile(self);
    }
    fn remove(app: &mut App, id: &str) {
        app.delete_profile(id);
    }
    fn fields(&mut self, ui: &mut Ui, app: &App, on: bool, place: &str) {
        // Eine Kennung für alle: der gewählte Reiter bleibt beim Wechsel der Gruppe stehen
        proto_ui::edit_settings(ui, app, &mut self.data, on, "group_settings", place);
    }
    fn name_taken() -> &'static str {
        t("Es gibt in diesem Bereich bereits Einstellungen mit diesem Namen.", "Settings with this name already exist in this scope.")
    }
    fn ask_delete() -> (&'static str, &'static str) {
        (t("Einstellungen löschen", "Delete settings"), t("Sollen die Einstellungen \"{}\" gelöscht werden?", "Delete the settings \"{}\"?"))
    }
    fn saved_log() -> (&'static str, &'static str) {
        (t("Gruppeneinstellungen gespeichert", "Group settings saved"), "Remoteject.GroupSettings.Save")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wie bei den Gruppenanmeldedaten: neue Gruppeneinstellungen beginnen im Bereich des
    /// markierten Ordners, Namen sind je Bereich eindeutig.
    #[test]
    fn group_settings_scope_choice() {
        let (_g, mut app) = crate::testutil::demo_app("sg", None);
        let rz = crate::testutil::demo_protected(&app).expect("geschützter Ordner der Demo");
        app.selected = Some(crate::app::Node::Folder(rz.id.clone()));
        let mut d = Groups::<SettingProfile>::new_in(&app, &crate::mainui::selected_folder(&app));
        d.start_new();
        assert!(same_id(&d.draft.as_ref().unwrap().scope, &rz.id), "vorbelegt");
        d.draft.as_mut().unwrap().name = "Profil A".into();
        d.save(&mut app).unwrap();
        app.reload_all();
        assert!(app.profiles.iter().any(|p| p.name == "Profil A" && p.is_group && same_id(&p.scope, &rz.id)), "Bereich A");
        let mut d = Groups::<SettingProfile>::new_in(&app, ROOT_FOLDER);
        d.start_new();
        assert!(same_id(&d.draft.as_ref().unwrap().scope, ROOT_FOLDER));
        d.draft.as_mut().unwrap().name = "Profil A".into();
        d.save(&mut app).unwrap();
        let mut d = Groups::<SettingProfile>::new_in(&app, &rz.id);
        d.start_new();
        d.draft.as_mut().unwrap().name = "profil a".into();
        assert!(d.save(&mut app).is_err(), "Name im Bereich doppelt");
        assert_eq!(app.profiles.iter().filter(|p| p.name.eq_ignore_ascii_case("Profil A")).count(), 2);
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
                let mut d = Groups::<SettingProfile>::new_in(app, ROOT_FOLDER);
                d.start_new();
                d.draft.as_mut().unwrap().name = "Gruppe".into();
                Box::new(d)
            },
            |app| app.profiles.iter().any(|x| x.is_group && x.name == "Gruppe"),
        );
        // Löschen wartet ebenso wenig
        let go = crate::saving::tests::hold(&app, false);
        crate::app::tests::click_on(&mut app, "Löschen", egui::PointerButton::Primary);
        crate::app::tests::click_on(&mut app, "Ja", egui::PointerButton::Primary);
        assert!(app.saving_busy() && app.profiles.iter().any(|x| x.name == "Gruppe"));
        drop(go);
        crate::testutil::settle(&mut app);
        assert!(!app.profiles.iter().any(|x| x.name == "Gruppe"));
    }
}
