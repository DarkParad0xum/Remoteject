//! Meine Anzeige für diese Verbindung: persönliche Ausnahme der RDP-Anzeige je Verbindung.
//! Je Block "wie mein Standard" (Block fehlt), "wie Verbindung" oder "eigene Werte".

use crate::saving::{self, Saving};
use crate::app::{App, DialogView};
use crate::dialogs::rdp_personal_ui::{block_editor, BlockState};
use crate::i18n::{t, tf};
use crate::model::*;
use crate::rdp_personal::{exception_for, ExBlock, LookVals, RdpException, SoundVals, WindowVals};
use crate::ui_util;
use egui::{vec2, RichText};

/// Rechtsklick auf die Verbindung > Meine Anzeige für diese Verbindung...
pub fn open(app: &mut App, conn_id: &str) {
    let Some(c) = app.conn(conn_id).cloned() else { return };
    if c.protocol != Protocol::Rdp {
        return;
    }
    let dlg = ExceptionDlg::new(app, &c);
    app.open_dialog(Box::new(dlg));
}

/// Foto (REMOTEJECT_DIALOG=rdpexception): Dialog der ersten RDP-Verbindung der Demo
pub fn demo(app: &mut App) {
    if let Some(id) = app.conns.iter().find(|c| !c.deleted && c.protocol == Protocol::Rdp).map(|c| c.id.clone()) {
        open(app, &id);
    }
}

/// Ein Block in Bearbeitung: fehlt = `Inherit`, sonst `Connection` oder `Own`. Gezeigt werden bei
/// `Inherit` der eigene Standard `def` (ohne ihn die Verbindung, `base`), bei `Connection` die
/// Verbindung, bei `Own` die eigenen Werte.
fn state_of<T: Clone>(b: &Option<ExBlock<T>>, def: Option<&T>, base: T) -> (BlockState, T) {
    match b {
        None => (BlockState::Inherit, def.cloned().unwrap_or(base)),
        Some(ExBlock::Connection) => (BlockState::Connection, base),
        Some(ExBlock::Own(v)) => (BlockState::Own, v.clone()),
    }
}

/// Beide Quellen eines Blocks: der eigene Standard (falls gesetzt) und die Verbindung.
struct Sources<T> {
    def: Option<T>,
    conn: T,
}

/// Nach dem Umschalten von `before` auf `st.0` die Werte der neuen Quelle zeigen (`state_of`);
/// "eigene Werte" beginnt mit dem zuletzt Gezeigten.
/// Liefert, ob die Quelle umgeschaltet wurde (dann neu zeichnen, die Werte stehen erst jetzt).
fn follow<T: Clone>(st: &mut (BlockState, T), before: BlockState, src: &Sources<T>) -> bool {
    if st.0 == before {
        return false;
    }
    match st.0 {
        BlockState::Inherit => st.1 = src.def.clone().unwrap_or_else(|| src.conn.clone()),
        BlockState::Connection => st.1 = src.conn.clone(),
        BlockState::Own => {}
    }
    true
}

fn block_of<T: Clone>(st: &(BlockState, T)) -> Option<ExBlock<T>> {
    match st.0 {
        BlockState::Inherit => None,
        BlockState::Connection => Some(ExBlock::Connection),
        BlockState::Own => Some(ExBlock::Own(st.1.clone())),
    }
}

struct ExceptionDlg {
    conn_id: String,
    name: String,
    window: (BlockState, WindowVals),
    look: (BlockState, LookVals),
    sound: (BlockState, SoundVals),
    /// Quellen je Block, für das Umschalten
    window_src: Sources<WindowVals>,
    look_src: Sources<LookVals>,
    sound_src: Sources<SoundVals>,
    /// Stand beim Öffnen: ohne Änderung wird nichts geschrieben
    orig: RdpException,
    error: Option<String>,
    /// Speichern im Hintergrund, auch das Entfernen
    saving: Saving<()>,
    removing: bool,
}

impl ExceptionDlg {
    fn new(app: &App, c: &Connection) -> Self {
        let base = match app.effective_settings(c) {
            ProtoSettings::Rdp(s) => s,
            _ => RdpSettings::default(),
        };
        let orig = exception_for(&app.prefs.rdp_exceptions, &c.id).cloned().unwrap_or_default();
        let def = &app.prefs.rdp_default;
        let window_src = Sources { def: def.window.clone(), conn: WindowVals::from_settings(&base) };
        let look_src = Sources { def: def.look.clone(), conn: LookVals::from_settings(&base) };
        let sound_src = Sources { def: def.sound.clone(), conn: SoundVals::from_settings(&base) };
        ExceptionDlg {
            conn_id: c.id.clone(),
            name: c.name.clone(),
            window: state_of(&orig.window, window_src.def.as_ref(), window_src.conn.clone()),
            look: state_of(&orig.look, look_src.def.as_ref(), look_src.conn.clone()),
            sound: state_of(&orig.sound, sound_src.def.as_ref(), sound_src.conn.clone()),
            window_src,
            look_src,
            sound_src,
            orig,
            error: None,
            saving: Saving::default(),
            removing: false,
        }
    }

    fn exception(&self) -> RdpException {
        RdpException { window: block_of(&self.window), look: block_of(&self.look), sound: block_of(&self.sound) }
    }

    /// Speichern ohne Oberfläche, wartend; `true`: Dialog schließen.
    #[cfg(test)]
    fn save(&mut self, app: &mut App) -> bool {
        if !self.removing && self.exception() == self.orig {
            return true;
        }
        let r = app.grouped(|app| self.save_in(app));
        self.error = r.err().map(String::from);
        self.error.is_none()
    }

    fn save_in(&mut self, app: &mut App) -> Result<(), crate::fault::Fault> {
        let ex = (!self.removing).then(|| self.exception());
        app.set_rdp_exception(&self.conn_id, ex)
    }
}

impl DialogView for ExceptionDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut open = true;
        let mut cancel = false;
        let busy = self.saving.busy();
        let refusal = app.favorite_refusal();
        let exists = !self.orig.is_empty();
        let title = tf("Meine Anzeige: {}", "My display: {}", &[&self.name]);
        let id = format!("rdp_exception_{}", self.conn_id);
        let (mut save, mut remove) = (false, false);
        ui_util::dialog_window(ctx, &id, crate::icons::Glyph::Monitor, &title, vec2(820.0, 330.0), &mut open, |ui| {
            ui.label(t(
                "Gilt nur für dein Konto und nur für diese Verbindung. Pro Block: wie dein Standard (Optionen > Einstellungen > Verbindungen > Meine RDP-Anzeige), wie die Verbindung oder eigene Werte.",
                "Applies to your account and this connection only. Per block: as your default (Options > Settings > Connections > My RDP display), as the connection, or own values.",
            ));
            if let Some(why) = self.error.as_ref().or(refusal.as_ref()) {
                ui.label(RichText::new(why).color(app.pal.danger));
            }
            ui.add_space(4.0);
            ui.scope(|ui| {
                self.saving.lock_fields(ui);
                let before = (self.window.0, self.look.0, self.sound.0);
                block_editor(ui, app, &id, true, &mut self.window, &mut self.look, &mut self.sound, refusal.is_none());
                let switched = follow(&mut self.window, before.0, &self.window_src)
                    | follow(&mut self.look, before.1, &self.look_src)
                    | follow(&mut self.sound, before.2, &self.sound_src);
                if switched {
                    ui.ctx().request_repaint();
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_enabled_ui(exists && !self.saving.shown(), |ui| {
                    if ui.button(t("Ausnahme entfernen", "Remove exception")).clicked() {
                        remove = true;
                    }
                });
                ui_util::footer_right(ui, |ui| {
                    (save, cancel) = saving::save_buttons(ui, app, &self.saving);
                    saving::save_note(ui, app, &self.saving);
                });
            });
        });
        if busy && (!open || cancel) {
            // Zurück zum Bearbeiten; lädt es schon hoch oder ist es gerade fertig, bleibt es dabei
            if app.cancel_saving(&mut self.saving) {
                return true;
            }
            open = true;
            cancel = false;
        }
        if save && !busy && self.exception() == self.orig {
            return false;
        }
        if (save || remove) && !busy {
            self.removing = remove;
            // Der Fehler steht im Dialog, der offen bleibt
            self.error = None;
            app.begin_saving(&mut self.saving, &self.name);
        }
        match app.drive_dialog(self, |d| &mut d.saving, Self::save_in) {
            Some(Ok(())) => return false,
            Some(Err(e)) => self.error = Some(e.text),
            None => {}
        }
        !cancel && open
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_rdp(app: &App) -> Connection {
        app.conns.iter().find(|c| !c.deleted && c.protocol == Protocol::Rdp).cloned().expect("RDP-Verbindung in der Demo")
    }

    #[test]
    fn exception_dialog_saves_and_removes() {
        let (_g, mut app) = crate::testutil::demo_app("t5-exc", None);
        let c = first_rdp(&app);
        let mut d = ExceptionDlg::new(&app, &c);
        assert_eq!(d.window.0, BlockState::Inherit, "keine Ausnahme: alle Blöcke wie mein Standard");
        assert!(d.save(&mut app), "unverändert: schließt ohne zu schreiben");
        assert!(app.prefs.rdp_exceptions.is_empty());
        d.window.0 = BlockState::Connection;
        assert!(d.save(&mut app));
        let ex = exception_for(&app.prefs.rdp_exceptions, &c.id).cloned().expect("Ausnahme");
        assert_eq!(ex, RdpException { window: Some(ExBlock::Connection), look: None, sound: None });
        // Eigene Werte
        let mut d = ExceptionDlg::new(&app, &c);
        assert_eq!(d.window.0, BlockState::Connection);
        let vals = WindowVals { display: RdpDisplay::Tab, resolution: "1280x800".into(), ..d.window.1.clone() };
        d.look.0 = BlockState::Own;
        d.window = (BlockState::Own, vals.clone());
        assert!(d.save(&mut app));
        let ex = exception_for(&app.prefs.rdp_exceptions, &c.id).cloned().unwrap();
        assert_eq!(ex.window, Some(ExBlock::Own(vals)));
        assert!(matches!(ex.look, Some(ExBlock::Own(_))));
        // Entfernen
        let mut d = ExceptionDlg::new(&app, &c);
        d.removing = true;
        assert!(d.save(&mut app));
        assert!(app.prefs.rdp_exceptions.is_empty(), "Eintrag weg");
    }

    /// "wie mein Standard" zeigt den eigenen Standard, wo einer gesetzt ist, sonst die Verbindung;
    /// "eigene Werte" beginnt mit dem Gezeigten.
    #[test]
    fn inherit_shows_own_default() {
        let (_g, mut app) = crate::testutil::demo_app("t5-exc-inherit", None);
        let c = first_rdp(&app);
        let base = match app.effective_settings(&c) {
            ProtoSettings::Rdp(s) => s,
            _ => panic!("kein RDP"),
        };
        let def = WindowVals { display: RdpDisplay::WindowMstsc, resolution: "1234x567".into(), ..WindowVals::default() };
        assert_ne!(def, WindowVals::from_settings(&base));
        app.set_rdp_default(crate::rdp_personal::RdpDefault { window: Some(def.clone()), ..Default::default() }).unwrap();
        let mut d = ExceptionDlg::new(&app, &c);
        assert_eq!(d.window, (BlockState::Inherit, def.clone()), "Standard gezeigt");
        assert_eq!(d.look, (BlockState::Inherit, LookVals::from_settings(&base)), "ohne Standard: Verbindung");
        d.window.0 = BlockState::Own;
        assert!(d.save(&mut app));
        assert_eq!(exception_for(&app.prefs.rdp_exceptions, &c.id).unwrap().window, Some(ExBlock::Own(def)));
        // "wie Verbindung" zeigt die Verbindung
        app.set_rdp_exception(&c.id, Some(RdpException { window: Some(ExBlock::Connection), ..Default::default() })).unwrap();
        let d = ExceptionDlg::new(&app, &c);
        assert_eq!(d.window, (BlockState::Connection, WindowVals::from_settings(&base)));
    }

    /// Ein Bild des Dialogs mit `events`; liefert die accesskit-Knoten (Beschriftung oder Wert, links, id).
    fn frame(ctx: &egui::Context, d: &mut ExceptionDlg, app: &mut App, events: Vec<egui::Event>) -> Vec<(String, f64, egui::accesskit::NodeId)> {
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 700.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            d.show(ui.ctx(), app);
        });
        out.textures_delta.clear();
        out.platform_output
            .accesskit_update
            .map(|u| u.nodes.iter().filter_map(|(id, n)| Some((n.label().or_else(|| n.value())?.to_string(), n.bounds().map(|b| b.x0).unwrap_or(-1.0), *id))).collect())
            .unwrap_or_default()
    }

    /// Klickt im Block ganz links (Fenster und Auflösung, `col` 0) bzw. weiter rechts auf den Umschalter `label`.
    fn switch_to(ctx: &egui::Context, d: &mut ExceptionDlg, app: &mut App, label: &str, col: usize) -> Vec<(String, f64, egui::accesskit::NodeId)> {
        let mut nodes = frame(ctx, d, app, vec![]);
        nodes.retain(|(l, _, _)| l == label);
        nodes.sort_by(|a, b| a.1.total_cmp(&b.1));
        let target = nodes.get(col).unwrap_or_else(|| panic!("{label} in Spalte {col}")).2;
        let req = egui::accesskit::ActionRequest { action: egui::accesskit::Action::Click, target_tree: egui::accesskit::TreeId::ROOT, target_node: target, data: None };
        frame(ctx, d, app, vec![egui::Event::AccessKitActionRequest(req)]);
        frame(ctx, d, app, vec![])
    }

    /// Umschalten im Dialog zeigt je Block die Werte der gewählten Quelle: "wie mein Standard" den
    /// eigenen Standard (ohne ihn die Verbindung), "wie Verbindung" die Verbindung, "eigene Werte"
    /// beginnt mit dem zuletzt Gezeigten. Gespeichert wird nur bei eigenen Werten mit Werten.
    #[test]
    fn switching_shows_values_of_the_source() {
        let (_g, mut app) = crate::testutil::demo_app("t5-exc-switch", None);
        let c = first_rdp(&app);
        let base = match app.effective_settings(&c) {
            ProtoSettings::Rdp(s) => s,
            _ => panic!("kein RDP"),
        };
        let conn = WindowVals::from_settings(&base);
        let def = WindowVals { display: RdpDisplay::Window, resolution: "1234x567".into(), ..WindowVals::default() };
        let own = WindowVals { display: RdpDisplay::Window, resolution: "999x777".into(), ..WindowVals::default() };
        assert!(conn != def && conn != own);
        app.set_rdp_default(crate::rdp_personal::RdpDefault { window: Some(def.clone()), ..Default::default() }).unwrap();
        app.set_rdp_exception(&c.id, Some(RdpException { window: Some(ExBlock::Own(own.clone())), look: Some(ExBlock::Own(LookVals::default())), ..Default::default() })).unwrap();
        let mut d = ExceptionDlg::new(&app, &c);
        assert_eq!(d.window, (BlockState::Own, own.clone()));
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        for _ in 0..4 {
            frame(&ctx, &mut d, &mut app, vec![]);
        }
        let shows = |nodes: &[(String, f64, egui::accesskit::NodeId)], v: &str| nodes.iter().any(|(l, _, _)| l == v);
        let mine = t("wie mein Standard", "as my default");
        let conn_l = t("wie Verbindung", "as connection");
        let own_l = t("eigene Werte", "own values");
        let n = switch_to(&ctx, &mut d, &mut app, mine, 0);
        assert_eq!(d.window, (BlockState::Inherit, def.clone()), "wie mein Standard: der Standard");
        assert!(shows(&n, "1234x567"), "Standard gezeigt");
        let n = switch_to(&ctx, &mut d, &mut app, conn_l, 0);
        assert_eq!(d.window, (BlockState::Connection, conn.clone()), "wie Verbindung: die Verbindung");
        assert!(shows(&n, &conn.resolution), "Verbindung gezeigt");
        switch_to(&ctx, &mut d, &mut app, own_l, 0);
        assert_eq!(d.window, (BlockState::Own, conn.clone()), "eigene Werte beginnen mit dem zuletzt Gezeigten");
        // Ohne eigenen Standard zeigt "wie mein Standard" die Verbindung (Block Darstellung)
        switch_to(&ctx, &mut d, &mut app, mine, 1);
        assert_eq!(d.look, (BlockState::Inherit, LookVals::from_settings(&base)));
        assert!(d.save(&mut app));
        let ex = exception_for(&app.prefs.rdp_exceptions, &c.id).cloned().unwrap();
        assert_eq!(ex, RdpException { window: Some(ExBlock::Own(conn)), look: None, sound: None });
    }

    #[test]
    fn exception_dialog_shows_error_and_stays_open() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-t5-exc-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = crate::testutil::open_app(&dir);
        const START: &str = "start-kennwort-1";
        app.db.file().unwrap().add_user("leser", "Leser", crate::dbfile::file::Role::Reader, crate::dbfile::file::Required::default(), START).unwrap();
        drop(app);
        let mut app = App::new(&egui::Context::default(), None);
        let l = app.login.as_mut().expect("Anmeldebildschirm");
        l.user = "leser".into();
        l.password = START.into();
        app.login_submit_blocking();
        assert!(app.db_ready());
        let why = app.favorite_refusal().expect("Pflichtwechsel offen");
        let c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        let mut d = ExceptionDlg::new(&app, &c);
        d.window.0 = BlockState::Connection;
        assert!(!d.save(&mut app), "bleibt offen");
        assert_eq!(d.error.as_deref(), Some(why.as_str()));
        assert!(app.prefs.rdp_exceptions.is_empty());
        // Der Grund steht im Dialog
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 700.0))), ..Default::default() };
        let mut nodes = Vec::new();
        for _ in 0..4 {
            let mut out = ctx.run_ui(raw.clone(), |ui| {
                d.show(ui.ctx(), &mut app);
            });
            out.textures_delta.clear();
            if let Some(u) = out.platform_output.accesskit_update {
                nodes = u.nodes;
            }
        }
        assert!(nodes.iter().any(|(_, n)| n.label().or_else(|| n.value()).is_some_and(|l| l == why)), "Grund als Text im Dialog");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn saves_in_background() {
        let (mut app, mut srv, _g) = crate::saving::tests::online();
        let mut c = Connection::new(crate::model::ROOT_FOLDER, Protocol::Rdp);
        c.name = "Alt".into();
        app.save_conn(c.clone());
        let id = c.id.clone();
        crate::saving::tests::dialog_flow(
            &mut app,
            &mut srv,
            true,
            t("Speichern", "Save"),
            |app| {
                let mut d = ExceptionDlg::new(app, &c);
                d.look.0 = BlockState::Own;
                Box::new(d)
            },
            |app| exception_for(&app.prefs.rdp_exceptions, &id).is_some(),
        );
    }
}
