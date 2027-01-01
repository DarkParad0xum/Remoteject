//! Hauptfenster: Menüleiste, Werkzeugleiste, Verbindungsbaum (Dock links), Tabs, Statuszeile.

use crate::app::{App, Node, Tab};
use crate::i18n::{t, tk};
use crate::icons::{self, Glyph};
use crate::model::*;
use crate::sections::{self, Section};
use crate::session::SessState;
use crate::ui_util;
use frameject::menu::{collapsed_items, collapsed_tree, submenu, Item};
use frameject::toolbar;
use frameject::fonts::UI_FONTS;
use frameject::{theme::bar, view};
use egui::{pos2, vec2, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, Ui, Vec2};

/// Symbol einer Baumzeile und die kleinste Zeilenhöhe dafür
const TREE_ICON: f32 = 18.0;
const ROW_H: f32 = 20.0;

/// Schrift des Verbindungsbaums ohne eigene Einstellung, in Pixeln.
const TREE_FONT_PX: f32 = 12.0;
/// Punkt in Pixel (96 dpi): die Einstellung `TreeFont` steht in pt.
const PT_TO_PX: f32 = 96.0 / 72.0;

/// Pixelgröße der Baumschrift aus der Einstellung `TreeFont` (pt, leer = Standard).
pub fn tree_font_px(setting: &str) -> f32 {
    setting.trim().parse::<f32>().ok().filter(|v| (6.0..=30.0).contains(v)).map(|pt| pt * PT_TO_PX).unwrap_or(TREE_FONT_PX)
}

/// Schrift des Baums: die des Programms in der Größe aus `TreeFont`.
pub(crate) fn tree_font(app: &App, bold: bool) -> FontId {
    let size = tree_font_px(&app.cfg_str("TreeFont"));
    if bold { crate::theme::bold(size) } else { FontId::proportional(size) }
}

/// Zeilenhöhe im Baum: wächst mit der Schrift, nie unter dem Platz für das Symbol. Schriften mit
/// übergroßem Zeilenabstand (Cambria Math) reißen den Baum nicht auseinander.
pub(crate) fn tree_row_h(ctx: &egui::Context, font: &FontId) -> f32 {
    ctx.fonts_mut(|f| f.row_height(font)).min(font.size * 1.7).ceil().max(ROW_H)
}

/// Lädt die Schrift des Programms, sobald sich die Einstellung geändert hat (auch beim Start).
fn sync_ui_font(app: &mut App, ctx: &egui::Context) {
    let want = app.cfg_str("UiFont");
    if app.ui_font != want {
        frameject::fonts::install(ctx, &want);
        app.ui_font = want;
    }
}

pub(crate) const INDENT: f32 = 19.0;

pub fn ui(app: &mut App, ui: &mut Ui) {
    app.frame_no += 1;
    sync_ui_font(app, ui.ctx());
    let pal = app.pal;

    // Erzwungener Kennwortwechsel oder "Anmeldung absichern": Menüleiste, Werkzeugleiste und Baum
    // ausgegraut. Die modale Ebene des Dialogs hält Maus und Tasten ab, Klicks über den
    // Bildschirmleser (AccessKit) aber nicht; ausgegraute Elemente nehmen auch die nicht an.
    let blocked = app.setup_pending();
    let menubar = menu_bar(app, ui, blocked);
    // Fokus des Baums: ein Klick nimmt ihn, `tree_panel` gibt ihn bei einem Klick in den Baum
    // zurück. Klicks in die Menüleiste und in offene Menüs (Popups) lassen ihn stehen, wie unter
    // Windows, wo ein Menü den Fokus danach zurückgibt.
    if let Some(p) = ui.input(|i| i.pointer.press_origin().filter(|_| i.pointer.any_pressed())) {
        let on_popup = ui.ctx().layer_id_at(p).is_some_and(|l| l.order == egui::Order::Foreground);
        if !menubar.contains(p) && !on_popup {
            app.tree_focus = false;
        }
    }
    if ready_for_keys(app) && !(toolbar_on(app) && app.cfg_bool("ToolbarSearch")) && search_hotkey(app, ui) {
        app.set_status("Info", t("Das Suchfeld ist ausgeblendet: Ansicht > Toolbar > Toolbar anpassen.", "The search box is hidden: View > Toolbar > Customize toolbar."));
    }
    if ready_for_keys(app) {
        tab_keys(app, ui);
    }
    // Werkzeugleiste samt Kontextmenü ruht während einer Anmeldung und gesperrt (wie die Menüs)
    let ready = app.db_ready() && !blocked;
    if toolbar_on(app) {
        let bar = ui_util::bar(ui, egui::Panel::top("toolbar"), pal.toolbar, toolbar_style(app).margin(), |ui| {
            ui.add_enabled_ui(ready, |ui| toolbar_ui(app, ui));
        });
        // Bricht die Toolbar um, malt egui sie einmal noch in der alten Höhe, darunter bliebe es
        // schwarz: denselben Durchlauf gleich mit der neuen wiederholen
        let height = bar.response.rect.height();
        let id = egui::Id::unique("toolbar-height");
        if ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or(id, height), height)) != height {
            ui.ctx().request_discard("Toolbar umgebrochen");
        }
    } else {
        egui::Panel::top("toolbar_off").exact_size(2.0).frame(egui::Frame::new().fill(pal.toolbar)).show(ui, |ui| {
            if !ready {
                ui.disable();
            }
            let r = ui.max_rect();
            let resp = ui.interact(r, egui::Id::new("tb_off"), Sense::click());
            resp.context_menu(|ui| toolbar_menu(app, ui));
        });
    }
    if app.cfg_bool("ShowStatusStrip") {
        ui_util::bar(ui, egui::Panel::bottom("status").exact_size(22.0), pal.status, egui::Margin { left: 4, right: 4, top: 3, bottom: 2 }, |ui| status_bar(app, ui));
    }

    if app.locked {
        egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.bg)).show(ui, |ui| lock_screen(app, ui));
        app.tab_rect = None;
        return;
    }

    let autohide = app.cfg_str("ConnectionTreeState") == "DockLeftAutoHide";
    // Streifen mit dem Reiter (zwischen Werkzeug- und Statusleiste) und der Reiter selbst: auf
    // seiner Höhe klappt der Baum auf
    let (mut strip, mut strip_tab) = (Rect::NOTHING, Rect::NOTHING);
    if autohide {
        let shown = egui::Panel::left("tree_strip").exact_size(24.0).resizable(false).frame(egui::Frame::new().fill(pal.bg)).show(ui, |ui| {
            // Reiter: Symbol oben, darunter der Name von oben nach unten
            let r = ui.max_rect();
            let galley = ui.painter().layout_no_wrap(t("Verbindungen", "Connections").to_string(), FontId::proportional(12.0), pal.text);
            let tab = Rect::from_min_size(r.min + vec2(2.0, 4.0), vec2(20.0, 4.0 + 16.0 + 4.0 + galley.size().x + 6.0));
            let resp = ui.interact(tab, egui::Id::new("tree_strip_tab"), Sense::click());
            ui_util::name_button(&resp, t("Verbindungen einblenden", "Show connections"));
            ui.painter().rect(tab, 0.0, if resp.hovered() || app.tree_peek { pal.select_weak } else { pal.dock_header }, Stroke::new(1.0, pal.border), StrokeKind::Inside);
            crate::icons::paint(ui.painter(), Rect::from_min_size(pos2(tab.left() + 2.0, tab.top() + 4.0), vec2(16.0, 16.0)), Glyph::TowerNet, app.dark());
            // Um 90 Grad im Uhrzeigersinn gedreht: die Zeile läuft nach unten, die Schrifthöhe liegt links vom Ankerpunkt
            let mut shape = egui::epaint::TextShape::new(pos2(tab.right() - 2.0, tab.top() + 24.0), galley, pal.text);
            shape.angle = std::f32::consts::FRAC_PI_2;
            ui.painter().add(shape);
            if resp.clicked() || resp.hovered() {
                app.tree_peek = true;
            }
            tab
        });
        (strip, strip_tab) = (shown.response.rect, shown.inner);
    }
    if autohide && app.tree_peek {
        // Rechts neben dem Streifen, oben bündig mit dem Reiter, unten bis zum Ende des Streifens:
        // nie über Werkzeug- oder Statusleiste
        let area = egui::Area::new(egui::Id::new("tree_peek")).fixed_pos(pos2(strip.right(), strip_tab.top())).order(egui::Order::Foreground);
        let r = area.show(ui.ctx(), |ui| {
            egui::Frame::new().fill(pal.tree_bg).stroke(Stroke::new(1.0, pal.border)).show(ui, |ui| {
                ui.set_width(app.tree_width.max(200.0));
                ui.set_height((strip.bottom() - strip_tab.top() - 2.0).max(100.0));
                tree_panel(app, ui, false);
            });
        });
        app.popup_open = true;
        let hovered = r.response.contains_pointer() || ui.ctx().pointer_hover_pos().map(|p| p.x < strip.right() + 2.0).unwrap_or(false);
        if !hovered && app.rename.is_none() && !egui::Popup::is_any_open(ui.ctx()) && ui.input(|i| i.pointer.has_pointer() || i.pointer.any_click()) {
            app.tree_peek = false;
        }
    }
    if !autohide {
        let tree = egui::Panel::left("tree")
            // Das Schloss hält auch den Baum fest: seine Breite bestimmt die der Sitzung daneben
            .resizable(!app.cfg_bool(crate::app::LOCK_SIZE_KEY))
            .default_size(app.tree_width)
            .size_range(140.0..=600.0)
            // Ohne eigenen Rahmen: rechts zieht egui die Trennlinie der Seitenleiste, oben liegt die der
            // Werkzeugleiste. Ein Rahmen verdoppelte beide zu 2 Pixeln.
            .frame(egui::Frame::new().fill(pal.tree_bg))
            .show(ui, |ui| tree_panel(app, ui, true));
        // Samt Trennlinie, so versteht `default_size` die Breite. Ohne sie wurde der Baum mit jedem Start
        // 1 Pixel schmaler und die Sitzung daneben breiter
        app.tree_width = tree.response.rect.width();
    }
    // Baum eingeklappt: der Infobereich bleibt stehen, solange eine Karte darin ist, als eigene
    // Spalte in Baumbreite neben dem Reiter; ein aufgeklappter Baum liegt darüber
    if autohide && !app.info_cards.is_empty() {
        egui::Panel::left("info_column").exact_size(app.tree_width.max(200.0)).resizable(false).frame(egui::Frame::new().fill(pal.tree_bg)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if !crate::infopanel::on_top(app) {
                ui.add_space((ui.available_height() - crate::infopanel::height(app)).max(0.0));
            }
            crate::infopanel::draw(app, ui);
        });
    }

    egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.bg)).show(ui, |ui| documents(app, ui));
}

// ---------------------------------------------------------------------------
// Menü

/// Breite einer Menüzeile: im Messdurchgang beim ersten Öffnen nur die eigene Breite (dort bietet
/// egui 600 Pixel an, sonst würde jedes Menü so breit), danach die ganze Breite des Menüs.
pub fn menu_row_width(ui: &Ui, natural: f32) -> f32 {
    let natural = natural.max(150.0);
    if ui.is_sizing_pass() {
        natural
    } else {
        natural.max(ui.available_width())
    }
}

pub fn mi(ui: &mut Ui, g: Glyph, text: &str) -> bool {
    Item::new(g, text).show(ui)
}

pub fn mi_enabled(ui: &mut Ui, g: Glyph, text: &str, enabled: bool) -> bool {
    Item::new(g, text).enabled(enabled).show(ui)
}

/// Menüeintrag, ausgegraut mit Grund beim Überfahren (`why`), `None`: bedienbar. Ein leerer
/// Grund graut nur aus.
fn mi_why(ui: &mut Ui, g: Glyph, text: &str, shortcut: &str, why: Option<&str>) -> bool {
    let item = Item::new(g, text).key(shortcut);
    if why == Some("") { item.enabled(false) } else { item.why(why) }.show(ui)
}

/// Menüeintrag mit Tastenkürzel rechts (leer: ohne).
fn mi_key(ui: &mut Ui, g: Glyph, text: &str, shortcut: &str, enabled: bool) -> bool {
    Item::new(g, text).key(shortcut).enabled(enabled).show(ui)
}

/// Container-Knoten für Screenreader, vor den Kindern anlegen, damit sie darunter hängen.
fn a11y_group(ui: &Ui, role: egui::Role, label: &str) {
    ui.ctx().accesskit_node_builder(ui.unique_id(), |n| {
        n.set_role(role);
        n.set_label(label);
    });
}

/// Menüzeile, zusammen mit der Titelleiste oder darunter. Liefert ihre Fläche.
fn menu_bar(app: &mut App, ui: &mut Ui, blocked: bool) -> Rect {
    let mut bar = std::mem::take(&mut app.title_bar);
    let (title, merged) = (crate::app::window_title(app), app.cfg_bool(crate::app::TITLE_KEY));
    let mut locked = app.cfg_bool(crate::app::LOCK_SIZE_KEY);
    bar.set_size_locked(locked);
    let app = std::cell::RefCell::new(app);
    let menus = |ui: &mut Ui| {
        if blocked {
            ui.disable();
        }
        let app = &mut *app.borrow_mut();
        let single = app.cfg_bool(crate::app::SINGLE_MENU_KEY);
        let button = frameject::menu::menus(ui, single, |ui| menus(app, ui));
        if let (true, Some(button)) = (app.shot_design, button) {
            egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&button));
        }
    };
    // Rechts außen das Schloss, daneben die Auflösung der Sitzung
    let right = |ui: &mut Ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let lock = frameject::titlebar::size_lock(ui, &mut locked);
            if lock.changed() {
                app.borrow_mut().set_cfg_bool(crate::app::LOCK_SIZE_KEY, locked);
            }
            Some(session_resolution(&app.borrow(), ui).map_or(lock.rect, |r| r.union(lock.rect)))
        })
        .inner
    };
    let rect = bar.show(ui, merged, &title, menus, right);
    app.borrow_mut().title_bar = bar;
    rect
}

fn menus(app: &mut App, ui: &mut Ui) {
    // Während einer Anmeldung wirkt nichts auf die Datenbank: nur Beenden und Hilfe
    let ready = app.db_ready();
    let tree = file_menu_labels(app);
    let tree: Vec<(String, Vec<&str>)> = tree.iter().map(|(l, subs)| (l.clone(), subs.iter().map(String::as_str).collect())).collect();
    let r = ui.menu_button(t("Datei", "File"), |ui| {
        ui.set_min_width(190.0);
        file_menu(app, ui);
    });
    collapsed_tree(ui, &r, &tree);
    let labels = edit_menu_labels(app);
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let r = ui
        .add_enabled_ui(ready, |ui| {
            ui.menu_button(t("Bearbeiten", "Edit"), |ui| {
                ui.set_min_width(220.0);
                edit_menu(app, ui);
            })
        })
        .inner;
    collapsed_items(ui, &r, &labels);
    let labels = show_menu_labels();
    let r = ui.add_enabled_ui(ready, |ui| ui.menu_button(t("Anzeigen", "Show"), |ui| show_menu(app, ui))).inner;
    collapsed_items(ui, &r, &labels);
    // Ansicht ändert keine Daten der Datenbank: wie Hilfe immer bedienbar (ohne Datenbank oder
    // ohne Schreibrecht im Konto gilt sie an diesem PC, `databases.json`)
    let tree = view_menu_labels();
    let tree: Vec<(String, Vec<&str>)> = tree.iter().map(|(l, subs)| (l.clone(), subs.iter().map(String::as_str).collect())).collect();
    let r = ui.menu_button(t("Ansicht", "View"), |ui| {
        ui.set_min_width(220.0);
        view_menu(app, ui);
    });
    if app.shot_design && !app.cfg_bool(crate::app::SINGLE_MENU_KEY) {
        egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&r.response));
    }
    collapsed_tree(ui, &r, &tree);
    let tree = options_menu_labels(app);
    let tree: Vec<(String, Vec<&str>)> = tree.iter().map(|(l, subs)| (l.clone(), subs.iter().map(String::as_str).collect())).collect();
    let r = ui.add_enabled_ui(ready, |ui| ui.menu_button(t("Optionen", "Options"), |ui| options_menu(app, ui))).inner;
    if app.shot_options {
        egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&r.response));
    }
    collapsed_tree(ui, &r, &tree);
    let labels = accounts_menu_labels(app);
    let r = ui.add_enabled_ui(ready, |ui| ui.menu_button(t("Sicherheit", "Security"), |ui| accounts_menu(app, ui))).inner;
    collapsed_items(ui, &r, &labels);
    help_menu(app, ui);
}

/// Neben dem Schloss in der Menüzeile die Auflösung der RDP-Sitzung im aktiven Tab. Wird es eng, fällt erst
/// die Beschriftung weg, dann alles: die Menüs haben Vorrang.
fn session_resolution(app: &App, ui: &mut Ui) -> Option<Rect> {
    if app.locked || !app.cfg_bool("ShowResolution") {
        return None;
    }
    let (size, area) = app.active_session().and_then(|id| app.sessions.resolution(id))?;
    let short = format!("{} x {}", size.0, size.1);
    let long = format!("{} {short}", t("Sitzungsauflösung:", "Session resolution:"));
    let room = ui.available_width() - 16.0;
    let fits = |s: &String| ui.painter().layout_no_wrap(s.clone(), egui::FontId::proportional(12.0), app.pal.text).size().x <= room;
    let text = [long, short].into_iter().find(fits)?;
    let hint = resolution_hint(size, area);
    ui.add_space(4.0);
    Some(ui.add(egui::Label::new(egui::RichText::new(text).size(12.0).color(app.pal.text)).selectable(false)).on_hover_text(hint).rect)
}

/// Hinweis zur Auflösung: bei angepasstem Bild (`area`, "Auflösung anpassen") auch der Maßstab in
/// Breite und Höhe.
fn resolution_hint((w, h): (i32, i32), area: Option<(i32, i32)>) -> String {
    let base = t("Auflösung der Sitzung am Server", "Resolution of the session on the server");
    let pct = |part: i32, whole: i32| (part as f32 * 100.0 / whole.max(1) as f32).round() as i32;
    match area.map(|(aw, ah)| (pct(aw, w), pct(ah, h))) {
        None | Some((100, 100)) => base.to_string(),
        Some((x, y)) => {
            let scale = crate::i18n::tf("Bild angepasst auf {} % der Breite und {} % der Höhe", "Picture fitted to {} % of the width and {} % of the height", &[&x.to_string(), &y.to_string()]);
            format!("{base}\n{scale}")
        }
    }
}

/// Datei-Menü: Datenbanken anlegen, öffnen, wechseln und schließen, Wartung der Datei, Sperren,
/// Beenden. Gesperrt oder während einer Anmeldung bleibt nur Beenden; ohne geöffnete
/// Datenbank nur Anlegen, Öffnen, Wechseln, aus der Liste nehmen und Beenden.
fn file_menu(app: &mut App, ui: &mut Ui) {
    use crate::dialogs::database as dbs;
    let can_open = app.can_open_db();
    let ready = app.db_ready();
    if mi_enabled(ui, Glyph::Database, t("Neue Datenbank ...", "New database ..."), can_open) {
        dbs::new_database(app);
    }
    if mi_enabled(ui, Glyph::Open, t("Datenbank öffnen ...", "Open database ..."), can_open) {
        dbs::open_database(app);
    }
    if mi_enabled(ui, Glyph::Server, t("Datenbank auf Server öffnen ...", "Open database on server ..."), can_open) {
        crate::dialogs::server::open(app);
    }
    let has_recent = !app.db_reg.recent(dbs::RECENT).is_empty();
    submenu(ui, Glyph::Logbook, t("Zuletzt verwendet", "Recently used"), can_open && has_recent, |ui| dbs::recent_menu(app, ui));
    if mi_enabled(ui, Glyph::Close, t("Schließen", "Close"), ready) {
        app.close_db_when_saved();
    }
    ui.separator();
    submenu(ui, Glyph::Database, t("Datenbankliste", "Database list"), can_open, |ui| dbs::list_menu(app, ui));
    let has_removable = !dbs::removable(app).is_empty();
    submenu(ui, Glyph::Remove, t("Aus Liste entfernen", "Remove from list"), can_open && has_removable, |ui| dbs::remove_menu(app, ui));
    ui.separator();
    // Nur eine Datenbankdatei, nur als Admin
    if mi_enabled(ui, Glyph::Server, t("Auf Server umziehen ...", "Move to server ..."), app.can_move_to_server()) {
        crate::dialogs::server::open_move(app);
    }
    ui.separator();
    if mi_enabled(ui, Glyph::Save, t("Backup", "Backup"), ready) {
        crate::backup::backup_interactive(app);
    }
    // Auch ohne Datenbank: eine Sicherung lässt sich dann als eigene Datenbank aufnehmen
    if mi_enabled(ui, Glyph::Refresh, t("Wiederherstellen", "Restore"), can_open) {
        crate::backup::restore_interactive(app);
    }
    if mi_enabled(ui, Glyph::Logbook, t("Aus früherem Stand zurückholen ...", "Bring back from earlier state ..."), crate::dialogs::oldstate::may_open(app)) {
        crate::dialogs::oldstate::open(app);
    }
    ui.separator();
    // Sperrt das ganze Programm, auch Sitzungen und geparkte Datenbanken
    if mi_enabled(ui, Glyph::Lock, t("Sperren", "Lock"), ready) {
        app.lock();
    }
    if mi(ui, Glyph::Exit, t("Beenden", "Exit")) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

/// Papierkorb leeren und Einträge zurückholen: mit Schreibrecht, Leser nur mit eigenem offenem
/// persönlichem Bereich (nur darin).
pub(crate) fn may_tidy(app: &App) -> bool {
    app.can_edit() || app.personal.as_deref().is_some_and(|p| app.can_edit_in(p))
}

/// Optionen > Datenbank-Einstellungen > Papierkorb: nach Rückfrage gelöschte Einträge und nicht mehr benutzte
/// Einstellungen endgültig entfernen.
pub(crate) fn clean_db(app: &mut App) {
    app.ask(
        t("Papierkorb leeren", "Empty recycle bin"),
        t("Gelöschte Einträge und nicht mehr benutzte Einstellungen endgültig entfernen?", "Permanently remove deleted entries and unused settings?"),
        Box::new(|app: &mut App| {
            let n = match app.db.purge_deleted() {
                Ok(n) => n,
                Err(e) => {
                    app.store_err(Err(e));
                    return;
                }
            };
            app.reload_all();
            app.log("Info", &format!("{} -> {n}", t("Datenbank bereinigt", "Database cleaned")), "Remoteject.CleanDb");
            app.info(t("Papierkorb leeren", "Empty recycle bin"), &crate::i18n::tf("{} Einträge entfernt.", "{} entries removed.", &[&n.to_string()]));
        }),
    );
}

/// Einträge des Datei-Menüs für Screenreader bei geschlossenem Menü, mit Untermenüs.
pub(crate) fn file_menu_labels(app: &App) -> Vec<(String, Vec<String>)> {
    use crate::dialogs::database as dbs;
    let s = |l: &str| (l.to_string(), Vec::new());
    let all: Vec<usize> = (0..app.db_reg.list.len()).collect();
    let mut v = vec![
        s(t("Neue Datenbank ...", "New database ...")),
        s(t("Datenbank öffnen ...", "Open database ...")),
        s(t("Datenbank auf Server öffnen ...", "Open database on server ...")),
        (t("Zuletzt verwendet", "Recently used").to_string(), dbs::names(app, &app.db_reg.recent(dbs::RECENT))),
        s(t("Schließen", "Close")),
        (t("Datenbankliste", "Database list").to_string(), dbs::names(app, &all)),
        (t("Aus Liste entfernen", "Remove from list").to_string(), dbs::names(app, &dbs::removable(app))),
        s(t("Auf Server umziehen ...", "Move to server ...")),
    ];
    for l in [t("Backup", "Backup"), t("Wiederherstellen", "Restore"), t("Aus früherem Stand zurückholen ...", "Bring back from earlier state ..."), t("Sperren", "Lock"), t("Beenden", "Exit")] {
        v.push(s(l));
    }
    v
}

/// Menü Bearbeiten: wirkt auf die Auswahl im Baum, mit denselben Funktionen wie die Kontextmenüs
/// und die Tasten des Baums.
fn edit_menu(app: &mut App, ui: &mut Ui) {
    let folder = selected_folder(app);
    let conn = selected_conn(app);
    let node = selected_node(app);
    let is_root = matches!(&node, Some(Node::Folder(id)) if same_id(id, ROOT_FOLDER));
    // Ohne Recht bleibt nur Kopieren (für eine andere Datenbank); Neues und Eingefügtes zählt im
    // Zielordner, Umbenennen und Löschen am Eintrag selbst
    let edit = app.can_edit_in(&folder);
    let node_edit = node.as_ref().is_some_and(|n| node_editable(app, n));
    let no_delete = node.as_ref().map(|n| delete_refusal(app, n)).unwrap_or(Some(String::new()));
    if mi_enabled(ui, Glyph::Tower, t("Neue Verbindung ...", "New connection ..."), edit) {
        crate::dialogs::conn_edit::open_new(app, &folder, None);
    }
    if mi_enabled(ui, Glyph::Folder, t("Neuer Ordner ...", "New folder ..."), edit) {
        new_folder(app);
    }
    ui.separator();
    if mi_key(ui, Glyph::Copy, t("Kopieren", "Copy"), t("Strg+C", "Ctrl+C"), conn.is_some()) {
        app.clipboard_conn = conn.clone();
    }
    if mi_key(ui, Glyph::Copy, t("Einfügen", "Paste"), t("Strg+V", "Ctrl+V"), edit && can_paste(app)) {
        paste_into(app, &folder);
    }
    if mi_key(ui, Glyph::Add, t("Duplizieren", "Duplicate"), t("Strg+D", "Ctrl+D"), node_edit && conn.is_some()) {
        if let Some(id) = &conn {
            duplicate(app, id);
        }
    }
    ui.separator();
    let no_rename = node.as_ref().map(|n| rename_refusal(app, n)).unwrap_or(Some(String::new()));
    if mi_why(ui, Glyph::Edit, t("Umbenennen", "Rename"), "F2", no_rename.as_deref()) {
        if let Some(n) = node.clone() {
            start_rename(app, n);
        }
    }
    if mi_why(ui, Glyph::Delete, t("Löschen", "Delete"), t("Entf", "Del"), if is_root { Some("") } else { no_delete.as_deref() }) {
        if let Some(n) = node {
            confirm_delete(app, n);
        }
    }
    if mi_key(ui, Glyph::Undo, undo_label(), t("Strg+Z", "Ctrl+Z"), app.undo_step().is_some()) {
        app.undo_last_delete();
    }
    ui.separator();
    // Beenden geht immer, falls das Recht inzwischen fehlt
    // Leser nur mit eigenem Bereich (darin dürfen sie zurückholen)
    if mi_enabled(ui, Glyph::Refresh, restore_label(app), may_tidy(app) || app.restore_mode) {
        toggle_restore_mode(app);
    }
}

/// Neuer Ordner im ausgewählten Ordner bzw. im Ordner der ausgewählten Verbindung, sonst in der
/// Wurzel (Bearbeiten > Neuer Ordner und Werkzeugleiste).
fn new_folder(app: &mut App) {
    let folder = selected_folder(app);
    crate::dialogs::folder_edit::open_new(app, &folder);
}

/// Bildschirmfoto: Rückfrage zum Löschen eines Ordners, mit `done` der Zustand danach.
pub fn demo_delete(app: &mut App, done: bool) {
    let ids: Vec<String> = app.folders.iter().filter(|f| !f.deleted && !same_id(&f.id, ROOT_FOLDER) && !app.in_personal(&f.id)).map(|f| f.id.clone()).collect();
    let Some(n) = ids.into_iter().find(|id| !app.children(id).1.is_empty()).map(Node::Folder) else { return };
    if done { { let seen = app.live_below(&n); app.delete_undoable(&n, seen) } } else { confirm_delete(app, n) }
}

/// Einträge des Menüs Bearbeiten für Screenreader bei geschlossenem Menü.
pub(crate) fn edit_menu_labels(app: &App) -> Vec<String> {
    [
        t("Neue Verbindung ...", "New connection ..."),
        t("Neuer Ordner ...", "New folder ..."),
        t("Kopieren", "Copy"),
        t("Einfügen", "Paste"),
        t("Duplizieren", "Duplicate"),
        t("Umbenennen", "Rename"),
        t("Löschen", "Delete"),
        undo_label(),
        restore_label(app),
    ]
    .iter()
    .map(|l| l.to_string())
    .collect()
}

fn undo_label() -> &'static str {
    t("Löschen rückgängig", "Undo delete")
}

fn restore_label(app: &App) -> &'static str {
    if app.restore_mode { t("Wiederherstellen beenden", "End restore mode") } else { t("Einträge wiederherstellen", "Restore entries") }
}

/// Einträge wiederherstellen ein oder aus, eingeschaltet nur ohne offene Verbindungen.
fn toggle_restore_mode(app: &mut App) {
    if !app.restore_mode && app.sessions.active_count() > 0 {
        app.info(t("Einträge wiederherstellen", "Restore entries"), t("Bitte zuerst alle Verbindungen trennen.", "Please disconnect all connections first."));
    } else {
        app.restore_mode = !app.restore_mode;
    }
}

/// Einträge des Menüs Aufgaben für Screenreader bei geschlossenem Menü.
fn show_menu_labels() -> Vec<&'static str> {
    vec![t("Übersicht", "Overview"), t("Sitzungen", "Sessions"), t("Verbindungscheck", "Connection check"), t("Logbuch", "Log book"), t("Serverlog", "Server log")]
}

/// Menü Anzeigen: alles, was sich als eigener Tab nur ansehen lässt.
fn show_menu(app: &mut App, ui: &mut Ui) {
    ui.set_min_width(200.0);
    if mi(ui, Glyph::Overview, t("Übersicht", "Overview")) {
        app.open_tab(Box::new(crate::tabs::overview::OverviewTab::default()));
    }
    if mi(ui, Glyph::Users, t("Sitzungen", "Sessions")) {
        let server = selected_target(app);
        app.open_tab(Box::new(crate::tabs::wts::WtsTab::new(&server)));
    }
    if mi(ui, Glyph::Search, t("Verbindungscheck", "Connection check")) {
        let v = crate::tabs::requirements::RequirementsTab::new(app);
        app.open_tab(Box::new(v));
    }
    ui.separator();
    if mi(ui, Glyph::Logbook, t("Logbuch", "Log book")) {
        let v = crate::tabs::logbook::LogbookTab::new(app);
        app.open_tab(Box::new(v));
    }
    if mi(ui, Glyph::Chart, t("Serverlog", "Server log")) {
        let v = crate::tabs::serverlog::ServerlogTab::new(app);
        app.open_tab(Box::new(v));
    }
}

/// Einträge des Menüs Konten für Screenreader bei geschlossenem Menü.
fn accounts_menu_labels(app: &App) -> Vec<&'static str> {
    let mut v = vec![t("Eigenes Kennwort ändern…", "Change own password…"), t("Anmeldung absichern…", "Secure sign-in…"), t("Anmeldung merken", "Remember sign-in")];
    v.extend(crate::dialogs::personal::key_labels(app));
    if crate::dialogs::users::can_manage_users(app) {
        v.push(t("Datenbankschlüssel erneuern…", "Renew database key…"));
        v.push(crate::dialogs::escrow::label());
        if crate::dialogs::superadmin::menu_visible(app) {
            v.push(crate::dialogs::superadmin::label(app));
        }
    }
    v.push(crate::dialogs::personal::label_create());
    v.push(t("Änderungsprotokoll", "Changelog"));
    v.push(t("Benutzerverwaltung…", "User management…"));
    v
}

/// Menü Sicherheit: das eigene Konto und, für Administratoren, die übrigen.
fn accounts_menu(app: &mut App, ui: &mut Ui) {
    ui.set_min_width(220.0);
    let blocked = app.login_blocked();
    if mi_why(ui, Glyph::Key, t("Eigenes Kennwort ändern…", "Change own password…"), "", blocked) {
        crate::dialogs::accounts::open_change_password(app);
    }
    if mi_why(ui, Glyph::Shield, t("Anmeldung absichern…", "Secure sign-in…"), "", blocked) {
        crate::dialogs::accounts::open_security(app);
    }
    // Der Weg zurück, wenn beim Anmelden "Auf diesem PC merken" angehakt war
    let on = app.is_remembered();
    if check_item_enabled(ui, on, Glyph::Check, t("Anmeldung merken", "Remember sign-in"), app.can_toggle_remember()) {
        app.set_remember_here(!on);
    }
    ui.separator();
    use crate::dialogs::personal as p;
    let m = p::area_menu(app);
    // "Benutzerverwaltung" nur für Administratoren, sonst ausgegraut
    let admin = crate::dialogs::users::can_manage_users(app);
    // Schlüssel: neuer Wiederherstellungscode (bei offenem eigenem Bereich), dazu für
    // Administratoren Datenbankschlüssel, Notfallschlüssel und Superadmin (für die übrigen gar nicht)
    if let Some(why) = &m.new_code {
        if mi_why(ui, Glyph::Key, p::label_new_code(), "", why.as_deref()) {
            p::renew_code(app);
        }
    }
    if admin {
        if mi(ui, Glyph::Key, t("Datenbankschlüssel erneuern…", "Renew database key…")) {
            crate::dialogs::rekey_db::open(app);
        }
        if mi(ui, Glyph::Shield, crate::dialogs::escrow::label()) {
            crate::dialogs::escrow::open(app);
        }
        // Ohne Notfallschlüssel ausgegraut, mit Hinweis
        let why = (!app.escrow_set).then(crate::dialogs::superadmin::no_escrow_text);
        if crate::dialogs::superadmin::menu_visible(app) && mi_why(ui, Glyph::User, crate::dialogs::superadmin::label(app), "", why) {
            crate::dialogs::superadmin::open(app);
        }
    }
    // Ohne Einträge im Schlüssel-Abschnitt kein zweiter Strich direkt unter dem ersten
    if admin || m.new_code.is_some() {
        ui.separator();
    }
    // Persönlicher Bereich: anlegen (ausgegraut mit Grund), gesperrt wiederherstellen oder verwerfen
    {
        if mi_why(ui, Glyph::User, p::label_create(), "", m.create.as_deref()) {
            p::create(app);
        }
        if let Some(why) = &m.restore {
            if mi_why(ui, Glyph::Refresh, p::label_restore(), "", why.as_deref()) {
                p::open_restore(app);
            }
        }
        if let Some(why) = &m.discard {
            if mi_why(ui, Glyph::Delete, p::label_discard(), "", why.as_deref()) {
                p::open_restore(app);
            }
        }
    }
    ui.separator();
    // Beides nur für Administratoren
    if mi_enabled(ui, Glyph::History, t("Änderungsprotokoll", "Changelog"), crate::tabs::audit::allowed(app)) {
        crate::tabs::audit::open(app);
    }
    if mi_enabled(ui, Glyph::Users, t("Benutzerverwaltung…", "User management…"), admin) {
        crate::dialogs::users::open_users(app);
    }
}

/// Menü Optionen: was für die Verbindungen gemeinsam gilt, Werkzeuge und ganz unten die Einstellungen.
fn options_menu(app: &mut App, ui: &mut Ui) {
    ui.set_min_width(210.0);
    if mi(ui, Glyph::Monitor, t("Gruppeneinstellungen", "Group settings")) {
        crate::dialogs::settings_groups::open(app);
    }
    if mi(ui, Glyph::Certificate, t("Gruppenanmeldedaten", "Group credentials")) {
        crate::dialogs::credentials::open(app);
    }
    ui.separator();
    if mi(ui, Glyph::AppWindow, t("Externe Anwendungen", "External applications")) {
        let v = crate::tabs::ext_apps::ExtAppsTab::new(app);
        app.open_tab(Box::new(v));
    }
    // Für alle Rollen, auch Leser und offline: Schlüssel im Profil des Windows-Benutzers
    if mi(ui, Glyph::SshKey, t("SSH-Schlüssel", "SSH keys")) {
        crate::tabs::ssh_keys::open(app);
    }
    if mi(ui, Glyph::Keyboard, t("Tastenfolgen", "Key sequences")) {
        let v = crate::tabs::keyseq::KeySeqTab::new(app);
        app.open_tab(Box::new(v));
    }
    submenu(ui, Glyph::Plugin, "Plugins", true, |ui| {
        ui.set_min_width(220.0);
        crate::plugins::menu(app, ui);
    });
    ui.separator();
    if mi(ui, Glyph::Database, t("Datenbank-Einstellungen...", "Database settings...")) {
        crate::dialogs::dbsettings::open(app);
    }
    if mi(ui, Glyph::Wrench, t("Einstellungen...", "Settings...")) {
        crate::dialogs::options::open(app);
    }
}

/// Einträge des Menüs Optionen für Screenreader bei geschlossenem Menü, mit Untermenüs.
fn options_menu_labels(app: &App) -> Vec<(String, Vec<String>)> {
    let s = |l: &str| (l.to_string(), Vec::new());
    vec![
        s(t("Gruppeneinstellungen", "Group settings")),
        s(t("Gruppenanmeldedaten", "Group credentials")),
        s(t("Externe Anwendungen", "External applications")),
        s(t("SSH-Schlüssel", "SSH keys")),
        s(t("Tastenfolgen", "Key sequences")),
        ("Plugins".into(), crate::plugins::menu_labels(app).into_iter().map(|(l, _)| l).collect()),
        s(t("Datenbank-Einstellungen...", "Database settings...")),
        s(t("Einstellungen...", "Settings...")),
    ]
}

/// Sprach-Einträge des Menüs Ansicht: Einstellung und Name.
fn lang_items() -> Vec<(&'static str, &'static str)> {
    let windows = ("", t("Sprache von Windows", "Language of Windows"));
    std::iter::once(windows).chain(crate::i18n::ALL.iter().map(|l| (l.code, l.own))).collect()
}

/// Ansicht: Leisten, Docking und Titel, darunter Themes, Schrift und Sprache. Gilt für das ganze
/// Programm (databases.json), auch ohne Datenbank, bei der Anmeldung und gesperrt.
fn view_menu(app: &mut App, ui: &mut Ui) {
    for (key, label) in [("ShowStatusStrip", t("Statusleiste", "Status bar")), ("ShowResolution", t("Auflösung der Sitzung", "Session resolution")), ("AllowEndUserDocking", t("Docking bei Verbindungen erlauben", "Allow docking of connections")), ("ShowActiveConnInTitle", t("Aktive Verbindung im Titel anzeigen", "Show active connection in title")), (crate::app::TITLE_KEY, t("Menü in der Titelleiste", "Menu in the title bar")), (crate::app::SINGLE_MENU_KEY, frameject::menu::single_label())] {
        let on = app.cfg_bool(key);
        if check_item(ui, on, Glyph::Check, label) {
            app.set_cfg_bool(key, !on);
        }
    }
    ui.separator();
    toolbar_options(app, ui, toolbar::view_menu);
    submenu(ui, Glyph::Info, t("Infobereich", "Info area"), true, |ui| {
        let top = crate::infopanel::on_top(app);
        for (want_top, label) in [(true, t("Über dem Verbindungsbaum", "Above the connection tree")), (false, t("Unter dem Verbindungsbaum", "Below the connection tree"))] {
            if check_item(ui, top == want_top, Glyph::Check, label) {
                app.set_cfg(crate::infopanel::KEY, if want_top { "Top" } else { "Bottom" });
                ui.close();
            }
        }
    });
    for (g, show_key, section, (de, en)) in SECTION_MENUS {
        submenu(ui, g, t(de, en), true, |ui| {
            let [show, up, down, reset] = section_menu_items();
            let on = app.cfg_bool(show_key);
            if check_item(ui, on, Glyph::Check, show) {
                app.set_cfg_bool(show_key, !on);
                ui.close();
            }
            ui.separator();
            for (g, label, upwards) in [(Glyph::ArrowUp, up, true), (Glyph::ArrowDown, down, false)] {
                if mi_enabled(ui, g, label, sections::can_step(app, section, upwards)) {
                    sections::step(app, section, upwards);
                }
            }
            ui.separator();
            if mi_enabled(ui, Glyph::Undo, reset, !sections::is_default(app)) {
                sections::reset(app);
            }
        });
    }
    ui.separator();
    if app.shot_design {
        frameject::menu::hold_open(ui.ctx(), "Themes");
    }
    let mut look = app.look;
    if view::themes_menu(ui, &mut look) {
        app.set_look(look);
    }
    let mut font = ui_font(&app.cfg_str("UiFont")).to_string();
    if view::font_menu(ui, &mut font, &UI_FONTS) {
        app.set_cfg("UiFont", &font);
        app.ui_font = font;
    }
    let mut size = app.text_size;
    if view::size_menu(ui, &mut size) {
        app.text_size = size;
        app.set_cfg("TextSize", &size.to_string());
    }
    submenu(ui, Glyph::Bold, tree_size_label(), true, |ui| {
        let cur = app.cfg_str("TreeFont");
        for (label, value) in tree_sizes(&cur) {
            if check_item(ui, (tree_font_px(&value) - tree_font_px(&cur)).abs() < 0.05, Glyph::Check, &label) {
                app.set_cfg("TreeFont", &value);
                ui.close();
            }
        }
    });
    submenu(ui, Glyph::Language, t("Sprache", "Language"), true, |ui| {
        let cur = app.cfg_str("Language");
        for (code, label) in lang_items() {
            if check_item(ui, cur == code, Glyph::Check, label) {
                app.set_language(code);
                ui.close();
            }
        }
    });
}

/// Schrift des Programms aus der Einstellung `UiFont`, Unbekanntes ist der Standard.
fn ui_font(setting: &str) -> &'static str {
    UI_FONTS.into_iter().find(|f| *f == setting).unwrap_or(UI_FONTS[0])
}

fn tree_size_label() -> &'static str {
    t("Schriftgröße Verbindungsbaum", "Connection tree font size")
}

/// Wählbare Größen im Baum (Beschriftung, Wert für `TreeFont`), Standard ist der leere Wert. Eine
/// andere, früher eingestellte Größe steht mit dabei.
fn tree_sizes(current: &str) -> Vec<(String, String)> {
    let default = TREE_FONT_PX / PT_TO_PX;
    let mut sizes: Vec<f32> = vec![8.0, 9.0, 10.0, 11.0, 12.0, 14.0, 16.0];
    let cur = tree_font_px(current) / PT_TO_PX;
    if !sizes.iter().any(|s| (s - cur).abs() < 0.05) {
        sizes.push(cur);
        sizes.sort_by(f32::total_cmp);
    }
    sizes
        .into_iter()
        .map(|pt| {
            let value = format!("{pt:.1}").trim_end_matches(".0").to_string();
            let shown = crate::i18n::decimal(&value);
            if (pt - default).abs() < 0.05 { (format!("{shown} pt ({})", t("Standard", "default")), String::new()) } else { (format!("{shown} pt"), value) }
        })
        .collect()
}

/// Einträge des Menüs Ansicht für Screenreader bei geschlossenem Menü.
fn view_menu_labels() -> Vec<(String, Vec<String>)> {
    let s = |l: &str| (l.to_string(), Vec::new());
    vec![
        s(t("Statusleiste", "Status bar")),
        s(t("Auflösung der Sitzung", "Session resolution")),
        s(t("Docking bei Verbindungen erlauben", "Allow docking of connections")),
        s(t("Aktive Verbindung im Titel anzeigen", "Show active connection in title")),
        s(t("Menü in der Titelleiste", "Menu in the title bar")),
        s(frameject::menu::single_label()),
        ("Toolbar".to_string(), toolbar::view_menu_labels().map(str::to_string).to_vec()),
        (t("Infobereich", "Info area").to_string(), vec![t("Über dem Verbindungsbaum", "Above the connection tree").to_string(), t("Unter dem Verbindungsbaum", "Below the connection tree").to_string()]),
    ]
    .into_iter()
    .chain(SECTION_MENUS.into_iter().map(|(_, _, _, (de, en))| (t(de, en).to_string(), section_menu_items().map(str::to_string).to_vec())))
    .chain([
        ("Themes".to_string(), [false, true].into_iter().flat_map(view::themes).map(|(_, l)| l.to_string()).chain([view::system_label().to_string(), view::gloss_label().to_string()]).collect()),
        (t("Schriftart", "Font").to_string(), UI_FONTS.map(str::to_string).to_vec()),
        (t("Schriftgröße", "Font size").to_string(), view::SIZES.map(|p| view::size_name(p).to_string()).to_vec()),
        (tree_size_label().to_string(), tree_sizes("").into_iter().map(|(l, _)| l).collect()),
        (t("Sprache", "Language").to_string(), lang_items().iter().map(|(_, l)| l.to_string()).collect()),
    ])
    .collect()
}

/// Ansicht > Favoriten, Persönlicher Bereich, RustDesk und Remotehilfe: Glyphe, Schalter zum Anzeigen, Abschnitt im
/// Baum, Name des Untermenüs.
const SECTION_MENUS: [(Glyph, &str, Section, (&str, &str)); 4] = [
    (Glyph::Star, "ShowFavorites", Section::Favorites, ("Favoriten", "Favorites")),
    (Glyph::User, "ShowPersonal", Section::Personal, ("Persönlicher Bereich", "Personal area")),
    (Glyph::RustDesk, "ShowRustDesk", Section::RustDesk, ("RustDesk", "RustDesk")),
    (Glyph::RemoteHelp, "ShowRemoteHelp", Section::RemoteHelp, ("Remotehilfe", "Remote help")),
];

/// Einträge der Untermenüs aus `SECTION_MENUS`.
fn section_menu_items() -> [&'static str; 4] {
    [t("Anzeigen", "Show"), t("Nach oben", "Move up"), t("Nach unten", "Move down"), t("Reihenfolge zurücksetzen", "Reset order")]
}

/// Hilfe wirkt nicht auf die Datenbank und bleibt auch während einer Anmeldung offen.
fn help_menu(app: &mut App, ui: &mut Ui) {
    let labels = [t("Kurzanleitung", "Quick guide"), t("Nach Updates suchen", "Check for updates"), t("Über Remoteject…", "About Remoteject…")];
    let r = ui.menu_button(t("Hilfe", "Help"), |ui| {
        ui.set_min_width(170.0);
        use crate::dialogs::about::Page;
        for (g, label, page) in [(Glyph::Help, labels[0], Page::Help), (Glyph::Refresh, labels[1], Page::Updates), (Glyph::Info, labels[2], Page::About)] {
            if page == Page::About {
                ui.separator();
            }
            if mi(ui, g, label) {
                crate::dialogs::about::open(app, page);
            }
        }
    });
    collapsed_items(ui, &r, &labels);
}

fn selected_target(app: &App) -> String {
    match &app.selected {
        Some(Node::Conn(id)) => app.conn(id).map(|c| c.target.clone()).unwrap_or_default(),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Werkzeugleiste

/// Einträge der Werkzeugleiste in der Standardreihenfolge: je ein Schalter (sichtbar ja/nein),
/// gespeichert wie das Menü Ansicht (`dbreg::GLOBAL_KEYS` und `dbreg::ACCOUNT_VIEW_KEYS`).
pub const TOOLBAR_KEYS: [&str; 17] = [
    "ToolbarSearch",
    "ToolbarNewConnection",
    "ToolbarNewFolder",
    "ToolbarOverview",
    "ToolbarLock",
    "ToolbarOtp",
    "ToolbarSshKeys",
    "ToolbarUsers",
    "ToolbarOptions",
    "ToolbarSettings",
    "ToolbarCredentials",
    "ToolbarQuickConnect",
    "ToolbarLog",
    "ToolbarSrvLog",
    "ToolbarAudit",
    "ToolbarScreenshot",
    "ToolbarTabSwap",
];

/// Reihenfolge der Einträge: kommagetrennte Schlüssel aus `TOOLBAR_KEYS`.
pub const TOOLBAR_ORDER_KEY: &str = "ToolbarOrder";

/// Symbol und Name eines Eintrags (Kontextmenü und Dialog "Toolbar anpassen").
pub fn toolbar_item(key: &str) -> (Glyph, &'static str) {
    match key {
        "ToolbarSearch" => (Glyph::Search, t("Suche", "Search")),
        "ToolbarNewConnection" => (Glyph::Tower, t("Neue Verbindung", "New connection")),
        "ToolbarNewFolder" => (Glyph::Folder, t("Neuer Ordner", "New folder")),
        "ToolbarOverview" => (Glyph::Overview, t("Übersicht", "Overview")),
        "ToolbarLock" => (Glyph::Lock, t("Sperren", "Lock")),
        "ToolbarUsers" => (Glyph::Users, t("Benutzerverwaltung", "User management")),
        "ToolbarOptions" => (Glyph::Wrench, t("Einstellungen", "Settings")),
        "ToolbarSettings" => (Glyph::Monitor, t("Gruppeneinstellungen", "Group settings")),
        "ToolbarCredentials" => (Glyph::Certificate, t("Gruppenanmeldedaten", "Group credentials")),
        "ToolbarQuickConnect" => (Glyph::Connect, "Quick Connect"),
        "ToolbarOtp" => (Glyph::Key, t("OTP anzeigen", "Show OTP")),
        "ToolbarSshKeys" => (Glyph::SshKey, t("SSH-Schlüssel", "SSH keys")),
        "ToolbarLog" => (Glyph::Logbook, t("Logbuch", "Log book")),
        "ToolbarSrvLog" => (Glyph::Chart, t("Serverlog", "Server log")),
        "ToolbarAudit" => (Glyph::History, t("Änderungsprotokoll", "Changelog")),
        "ToolbarScreenshot" => (Glyph::Camera, t("Screenshot", "Screenshot")),
        "ToolbarTabSwap" => (Glyph::TabSwap, t("Automatischer Tabwechsel", "Automatic tab switching")),
        _ => (Glyph::Help, ""),
    }
}

/// Reihenfolge aus dem Wert von `ToolbarOrder` (`frameject::toolbar::order`). Leer heißt Standardreihenfolge.
pub fn toolbar_order_from(setting: &str) -> Vec<&'static str> {
    toolbar::order(setting, &TOOLBAR_KEYS)
}

/// Reihenfolge der Werkzeugleiste (Leiste, Kontextmenü und Dialog).
pub fn toolbar_order(app: &App) -> Vec<&'static str> {
    toolbar_order_from(&app.cfg_str(TOOLBAR_ORDER_KEY))
}

/// Schlüssel für Beschriftung und Größe der Werkzeugleiste
pub const TOOLBAR_LABELS_KEY: &str = "ToolbarLabels";
pub const TOOLBAR_SIZE_KEY: &str = "ToolbarSize";

pub fn toolbar_style(app: &App) -> toolbar::Style {
    toolbar::Style { size: toolbar::Size::from_setting(&app.cfg_str(TOOLBAR_SIZE_KEY)), labels: app.cfg_bool(TOOLBAR_LABELS_KEY) }
}

pub fn set_toolbar_style(app: &mut App, style: toolbar::Style) {
    app.set_cfg(TOOLBAR_SIZE_KEY, style.size.setting());
    app.set_cfg_bool(TOOLBAR_LABELS_KEY, style.labels);
}

fn toolbar_ui(app: &mut App, ui: &mut Ui) {
    let style = toolbar_style(app);
    let keys: Vec<&'static str> = toolbar_order(app).into_iter().filter(|k| app.cfg_bool(k)).chain([TOOLBAR_PLUGINS]).collect();
    let back = toolbar::rows(ui, style, &keys, |ui, key| {
        if key == TOOLBAR_PLUGINS {
            crate::plugins::toolbar(app, ui, style);
        } else {
            toolbar_entry(app, ui, key, style);
        }
    });
    back.context_menu(|ui| toolbar_menu(app, ui));
}

/// Knöpfe der Plugins, immer am Ende der Werkzeugleiste
const TOOLBAR_PLUGINS: &str = "Plugins";

fn ready_for_keys(app: &App) -> bool {
    app.db_ready() && !app.locked
}

/// Strg+Tab und Strg+Umschalt+Tab wechseln den Tab, Strg+F4 und Strg+W schließen ihn. In einer RDP-,
/// VNC- oder Web-Sitzung gehören die Tasten ihr, Strg+W im Terminal löscht dort ein Wort.
fn tab_keys(app: &mut App, ui: &mut Ui) {
    use egui::{Key, Modifiers};
    if app.tabs.is_empty() || app.setup_pending() || !app.dialogs.is_empty() || view_captures_keys(app) {
        return;
    }
    let (back, next, close) = ui.input_mut(|i| (i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab), i.consume_key(Modifiers::CTRL, Key::Tab), i.consume_key(Modifiers::CTRL, Key::F4)));
    let close = close || !terminal_focused(app) && ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::W));
    let n = app.tabs.len();
    if back {
        app.active_tab = (app.active_tab.min(n - 1) + n - 1) % n;
    } else if next {
        app.active_tab = (app.active_tab + 1) % n;
    }
    if close {
        app.close_tab(app.active_tab);
    }
}

/// Strg+F gedrückt und für die Suche gedacht?
fn search_hotkey(app: &App, ui: &Ui) -> bool {
    // Nicht am erzwungenen Kennwortwechsel oder "Anmeldung absichern" vorbei (der Fokus
    // ginge sonst ins Suchfeld)
    // Strg+F im Terminal gehört dem Programm darin (bash: ein Zeichen vor). Die Werkzeugleiste
    // kommt vor dem Tab dran, das Terminal kann es ihr also nicht vorher wegnehmen
    app.dialogs.is_empty() && !app.setup_pending() && !terminal_focused(app) && !view_captures_keys(app) && ui.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::F))
}

/// Knopf mit kurzer Beschriftung, der volle Name aus `toolbar_item` steht im Tooltip. Rückgabe: angeklickt?
fn short_button(ui: &mut Ui, key: &str, short: &str, style: toolbar::Style) -> bool {
    let (glyph, name) = toolbar_item(key);
    if style.labels && short != name {
        toolbar::button(ui, glyph, short, false, style).on_hover_text(name).clicked()
    } else {
        toolbar::button(ui, glyph, name, false, style).clicked()
    }
}

/// Ein Eintrag der Werkzeugleiste (Schlüssel aus `TOOLBAR_KEYS`) samt seiner Wirkung.
fn toolbar_entry(app: &mut App, ui: &mut Ui, key: &str, style: toolbar::Style) {
    match key {
        "ToolbarSearch" => {
            let field = toolbar_field(ui, &mut app.search, "search_box", t("Suche", "Search"), style);
            let resp = ui.add(field);
            if resp.changed() {
                expand_for_search(app);
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.shift) {
                // Shift+Enter: genau ein Treffer -> sofort verbinden und Suche leeren
                let hits: Vec<String> = app.conns.iter().filter(|c| !c.deleted && matches_search(app, c)).map(|c| c.id.clone()).collect();
                if hits.len() == 1 {
                    app.search.clear();
                    app.connect(&hits[0], None);
                }
            }
            if search_hotkey(app, ui) {
                ui.memory_mut(|m| m.request_focus(egui::Id::new("search_box")));
            }
            if toolbar::button(ui, Glyph::Search, "", false, style).on_hover_text(t("Suchen", "Search")).clicked() {
                expand_for_search(app);
                ui.memory_mut(|m| m.request_focus(egui::Id::new("search_box")));
            }
        }
        "ToolbarNewConnection" => {
            let edit = app.can_edit_in(&selected_folder(app));
            if ui.add_enabled_ui(edit, |ui| toolbar::button(ui, Glyph::Tower, t("Neue Verbindung", "New connection"), false, style)).inner.clicked() {
                let folder = selected_folder(app);
                crate::dialogs::conn_edit::open_new(app, &folder, None);
            }
        }
        "ToolbarNewFolder" => {
            let edit = app.can_edit_in(&selected_folder(app));
            if ui.add_enabled_ui(edit, |ui| toolbar::button(ui, Glyph::Folder, t("Neuer Ordner", "New folder"), false, style)).inner.clicked() {
                new_folder(app);
            }
        }
        "ToolbarOverview" => {
            if toolbar::button(ui, Glyph::Overview, t("Übersicht", "Overview"), false, style).clicked() {
                app.open_tab(Box::new(crate::tabs::overview::OverviewTab::default()));
            }
        }
        "ToolbarLock" => {
            if toolbar::button(ui, Glyph::Lock, t("Sperren", "Lock"), false, style).clicked() {
                app.lock();
            }
        }
        // Nur für Administratoren, wie Sicherheit > Benutzerverwaltung; sonst fehlt der Knopf
        "ToolbarUsers" => {
            if crate::dialogs::users::can_manage_users(app) && short_button(ui, key, t("Benutzer", "Users"), style) {
                crate::dialogs::users::open_users(app);
            }
        }
        "ToolbarQuickConnect" => {
            let field = toolbar_field(ui, &mut app.quick, "quick_box", "Quick Connect", style);
            let resp = ui.add(field);
            let hist = crate::dialogs::quick_connect::history(app);
            // Der Klick auf einen Eintrag nimmt dem Feld schon beim Drücken den Fokus: die Liste bleibt
            // stehen, bis die Maustaste wieder oben ist, sonst träfe er ins Leere
            let open_id = egui::Id::new("quick_history");
            let pressed = ui.input(|i| i.pointer.any_down() || i.pointer.any_released());
            let open = resp.has_focus() || (pressed && ui.data(|d| d.get_temp::<bool>(open_id).unwrap_or(false)));
            let open = open && !hist.is_empty() && app.quick.is_empty();
            ui.data_mut(|d| d.insert_temp(open_id, open));
            if open {
                egui::Popup::from_response(&resp).open(true).show(|ui| {
                    for h in hist {
                        if ui.selectable_label(false, h.as_str()).clicked() {
                            app.quick = h;
                        }
                    }
                });
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                app.quick_connect_dispatch();
            }
            if toolbar::button(ui, Glyph::Connect, t("Verbinden", "Connect"), false, style).clicked() {
                app.quick_connect_dispatch();
            }
        }
        "ToolbarOptions" | "ToolbarSettings" | "ToolbarCredentials" => {
            let (g, label) = toolbar_item(key);
            if toolbar::button(ui, g, label, false, style).clicked() {
                match key {
                    "ToolbarOptions" => crate::dialogs::options::open(app),
                    "ToolbarSettings" => crate::dialogs::settings_groups::open(app),
                    _ => crate::dialogs::credentials::open(app),
                }
            }
        }
        "ToolbarLog" => {
            if toolbar::button(ui, Glyph::Logbook, t("Logbuch", "Log book"), false, style).clicked() {
                let v = crate::tabs::logbook::LogbookTab::new(app);
                app.open_tab(Box::new(v));
            }
        }
        "ToolbarSrvLog" => {
            if toolbar::button(ui, Glyph::Chart, t("Serverlog", "Server log"), false, style).clicked() {
                let v = crate::tabs::serverlog::ServerlogTab::new(app);
                app.open_tab(Box::new(v));
            }
        }
        // Nur für Administratoren (wie das Menü); eingeschaltet bei allen anderen nicht
        // ausgegraut, sondern weg
        "ToolbarAudit" => {
            if crate::tabs::audit::allowed(app) && short_button(ui, key, t("Protokoll", "Changelog"), style) {
                crate::tabs::audit::open(app);
            }
        }
        "ToolbarScreenshot" => {
            ui.spacing_mut().item_spacing.x = 0.0;
            if toolbar::button(ui, Glyph::Camera, t("Screenshot", "Screenshot"), false, style).clicked() {
                app.take_session_screenshot();
            }
            let more = toolbar::arrow(ui, t("Screenshot: Ausschnitt oder Zwischenablage", "Screenshot: section or clipboard"), style);
            egui::Popup::menu(&more).show(|ui| {
                ui.set_min_width(210.0);
                if mi(ui, Glyph::Image, t("Ausschnitt ...", "Section ...")) {
                    app.request_shot(crate::app::ShotKind::Snip);
                }
                if mi(ui, Glyph::Copy, t("Ganze Sitzung kopieren", "Copy whole session")) {
                    app.request_shot(crate::app::ShotKind::Copy);
                }
                if mi(ui, Glyph::Save, t("Ganze Sitzung speichern", "Save whole session")) {
                    app.request_shot(crate::app::ShotKind::Save);
                }
            });
            ui.spacing_mut().item_spacing.x = 4.0;
        }
        "ToolbarOtp" => {
            let target = otp_target(app);
            let tip = if target.is_some() {
                t("Aktuellen OTP-Code der gewählten Verbindung anzeigen", "Show the current OTP code of the selected connection")
            } else {
                t("Die gewählte Verbindung hat kein OTP-Geheimnis", "The selected connection has no OTP secret")
            };
            let r = ui.add_enabled_ui(target.is_some(), |ui| toolbar::button(ui, Glyph::Key, "OTP", false, style)).inner.on_hover_text(tip).on_disabled_hover_text(tip);
            if r.clicked() {
                if let Some(id) = target {
                    crate::dialogs::otp_view::open(app, &id);
                }
            }
        }
        // Für alle Rollen, auch offline: es geht um die Schlüssel des Windows-Benutzers
        "ToolbarSshKeys" => {
            if toolbar::button(ui, Glyph::SshKey, t("SSH-Schlüssel", "SSH keys"), false, style).clicked() {
                crate::tabs::ssh_keys::open(app);
            }
        }
        "ToolbarTabSwap" => {
            let on = app.tab_swap;
            if toolbar::button(ui, Glyph::TabSwap, t("Automatischer Tabwechsel", "Automatic tab switching"), on, style).clicked() {
                app.tab_swap = !app.tab_swap;
                app.last_swap = std::time::Instant::now();
            }
        }
        _ => {}
    }
}

/// Eingabefeld der Werkzeugleiste: `name` steht davor, ohne Beschriftung blass im leeren Feld.
fn toolbar_field<'a>(ui: &mut Ui, text: &'a mut String, id: &'static str, name: &'static str, style: toolbar::Style) -> egui::TextEdit<'a> {
    let field = egui::TextEdit::singleline(text).desired_width(146.0).margin(style.field_margin()).align(egui::Align2::LEFT_CENTER).id(egui::Id::new(id));
    if style.labels {
        ui.label(name);
        field
    } else {
        field.hint_text(name)
    }
}

/// Verbindung für "OTP anzeigen" in der Werkzeugleiste: die der aktiven Sitzung, sonst die im Baum
/// gewählte; nur wenn ihre Zugangsdaten ein gültiges OTP-Geheimnis tragen.
fn otp_target(app: &App) -> Option<String> {
    let id = app.active_session().and_then(|s| app.sessions.get(s)).map(|s| s.spec.conn_id.clone()).filter(|id| !id.is_empty()).unwrap_or_else(|| app.selected_conn_id());
    (!id.is_empty() && crate::dialogs::otp_view::secret_of(app, &id).is_some()).then_some(id)
}

/// Kontextmenü der Werkzeugleiste: Haken je Eintrag in der Reihenfolge der Leiste, darunter `toolbar_options`.
fn toolbar_menu(app: &mut App, ui: &mut Ui) {
    ui.set_min_width(210.0);
    for key in toolbar_order(app) {
        if (key == "ToolbarAudit" && !crate::tabs::audit::allowed(app)) || (key == "ToolbarUsers" && !crate::dialogs::users::can_manage_users(app)) {
            continue;
        }
        let (g, label) = toolbar_item(key);
        let on = app.cfg_bool(key);
        if check_item(ui, on, g, label) {
            app.set_cfg_bool(key, !on);
        }
    }
    ui.separator();
    toolbar_options(app, ui, toolbar::options);
}

/// Anzeigen, Beschriftung, Größe und Anpassen der Werkzeugleiste, im Kontextmenü und unter Ansicht > Toolbar.
fn toolbar_options(app: &mut App, ui: &mut Ui, show: fn(&mut Ui, &mut bool, &mut toolbar::Style) -> toolbar::Picked) {
    let (mut on, mut style) = (toolbar_on(app), toolbar_style(app));
    let picked = show(ui, &mut on, &mut style);
    if picked.changed {
        if on != toolbar_on(app) {
            set_toolbar(app, on);
        }
        if style != toolbar_style(app) {
            set_toolbar_style(app, style);
        }
    }
    if picked.customize {
        crate::dialogs::toolbar::open(app);
    }
}

/// Toolbar zu sehen? Es gibt zwei Schalter dafür (Menü Ansicht und Kontextmenü der Leiste),
/// hier wirken beide als einer (`set_toolbar`).
fn toolbar_on(app: &App) -> bool {
    app.cfg_bool("MainToolbar") && app.cfg_bool("ShowToolbar")
}

fn set_toolbar(app: &mut App, on: bool) {
    app.set_cfg_bool("ShowToolbar", on);
    app.set_cfg_bool("MainToolbar", on);
}

fn check_item(ui: &mut Ui, on: bool, g: Glyph, text: &str) -> bool {
    check_item_enabled(ui, on, g, text, true)
}

/// Menüeintrag mit Haken, ausgegraut ohne `enabled`; meldet Haken und Zustand dem
/// Bildschirmleser.
fn check_item_enabled(ui: &mut Ui, on: bool, g: Glyph, text: &str, enabled: bool) -> bool {
    let enabled = enabled && ui.is_enabled();
    let font = egui::TextStyle::Button.resolve(ui.style());
    let w = menu_row_width(ui, ui.painter().layout_no_wrap(text.to_string(), font.clone(), Color32::BLACK).size().x + 50.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 22.0), if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::MenuItemCheckBox, enabled, on, text));
    if resp.hovered() && enabled {
        ui.painter().rect(rect, 0.0, ui.visuals().widgets.hovered.weak_bg_fill, Stroke::new(1.0, ui.visuals().selection.bg_fill.gamma_multiply(0.6)), StrokeKind::Inside);
    }
    let ir = Rect::from_min_size(rect.min + vec2(4.0, 3.0), vec2(16.0, 16.0));
    if g != Glyph::Check {
        if on {
            ui.painter().rect(ir.expand(1.0), 1.0, ui.visuals().selection.bg_fill.gamma_multiply(0.25), Stroke::new(1.0, ui.visuals().selection.bg_fill), StrokeKind::Inside);
        }
        icons::paint(ui.painter(), ir, g, ui.visuals().dark_mode);
    } else if on {
        frameject::icon::Icon::paint(&frameject::look::Art::Check, ui.painter(), ir, ui.visuals().dark_mode, enabled);
    }
    let color = if enabled { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
    ui.painter().text(pos2(rect.left() + 34.0, rect.center().y), Align2::LEFT_CENTER, text, font, color);
    resp.clicked()
}

fn expand_for_search(app: &mut App) {
    if app.search.trim().is_empty() {
        return;
    }
    // Ordner mit Treffern aufklappen (nur Anzeige, ohne Speichern)
    let hits: Vec<String> = app.conns.iter().filter(|c| !c.deleted && matches_search(app, c)).map(|c| c.parent.clone()).collect();
    let mut open = Vec::new();
    for p in hits {
        for f in app.ancestors(&p) {
            open.push(f.id.clone());
        }
    }
    for id in open {
        if let Some(f) = app.folder_mut(&id) {
            f.expanded = true;
        }
    }
}

pub fn matches_search(app: &App, c: &Connection) -> bool {
    let q = app.search.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    if c.name.to_lowercase().contains(&q) || c.target.to_lowercase().contains(&q) {
        return true;
    }
    if app.cfg_bool("SearchDescription") && (c.description.to_lowercase().contains(&q) || c.description_ex.to_lowercase().contains(&q)) {
        return true;
    }
    if app.cfg_bool("SearchAdditionData") && c.extra.iter().any(|nv| nv.name.to_lowercase().contains(&q) || nv.value.to_lowercase().contains(&q)) {
        return true;
    }
    false
}

fn folder_has_match(app: &App, folder: &str) -> bool {
    let (fs, cs) = app.children(folder);
    cs.iter().any(|c| matches_search(app, c)) || fs.iter().any(|f| folder_has_match(app, &f.id))
}

// ---------------------------------------------------------------------------
// Verbindungsbaum

/// `with_info`: Infobereich mit zeichnen (angepinnter Baum). Klappt der Baum nur auf, steht der
/// Infobereich in seiner eigenen Spalte (`info_column`) und hier nicht noch einmal.
fn tree_panel(app: &mut App, ui: &mut Ui, with_info: bool) {
    // Wie Menü und Werkzeugleiste (siehe `ui`)
    if app.setup_pending() {
        ui.disable();
    }
    let pal = app.pal;
    a11y_group(ui, egui::Role::Pane, t("Verbindungen", "Connections"));
    ui.spacing_mut().item_spacing.y = 0.0;
    // Dock-Kopf mit dem Namen der aktiven Datenbank und Pin
    let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
    let active = matches!(app.selected, Some(_));
    ui.painter().add(bar(hr, if active { pal.dock_header_active } else { pal.dock_header }, &pal));
    ui.painter().text(pos2(hr.left() + 6.0, hr.center().y), Align2::LEFT_CENTER, app.db_name(), FontId::proportional(12.5), pal.text);
    let pin = Rect::from_center_size(pos2(hr.right() - 10.0, hr.center().y), vec2(12.0, 12.0));
    // Das Schloss neben den Fensterknöpfen hält auch den Baum an seinem Platz
    let fixed = app.cfg_bool(crate::app::LOCK_SIZE_KEY);
    let mut painter = ui.painter().clone();
    if fixed {
        painter.multiply_opacity(0.4);
    }
    icons::paint(&painter, pin, Glyph::Pin, pal.dark);
    let pin = ui.interact(pin.expand(3.0), ui.id().with("tree_pin"), if fixed { Sense::hover() } else { Sense::click() });
    let label = t("Automatisch ausblenden", "Auto hide");
    pin.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !fixed && ui.is_enabled(), label));
    let hint = if fixed { t("Automatisch ausblenden: gesperrt durch das Schloss oben rechts", "Auto hide: locked by the padlock at the top right") } else { label };
    if pin.on_hover_text(hint).clicked() {
        let hidden = app.cfg_str("ConnectionTreeState") == "DockLeftAutoHide";
        app.set_cfg("ConnectionTreeState", if hidden { "DockLeft" } else { "DockLeftAutoHide" });
        app.tree_peek = false;
    }

    // Kopf und Baum ohne Abstand, dazwischen die dunkle Kante des Dock-Kopfs (gemessen: Bild 67)
    let edge = if pal.look.is_some() { pal.grid_line } else if pal.dark { Color32::from_gray(70) } else { Color32::from_rgb(130, 135, 144) };
    ui.painter().hline(hr.x_range(), hr.bottom() + 0.5, Stroke::new(1.0, edge));
    // Ohne Datenbank bleibt der Baum leer, ohne Kontextmenü und Tasten (nichts in den Platzhalter)
    if app.no_db() {
        return;
    }
    // Klick in den Baum selbst; ein Kontextmenü darüber liegt auf eigener Ebene und zählt nicht
    let area = ui.max_rect();
    if let Some(p) = ui.input(|i| i.pointer.press_origin().filter(|_| i.pointer.any_pressed())) {
        if area.contains(p) && ui.ctx().layer_id_at(p) == Some(ui.layer_id()) {
            app.tree_focus = true;
        }
    }
    // Infobereich oben oder unten (Ansicht > Infobereich): der Baum gibt ihm so viel Höhe ab,
    // wie seine Karten brauchen
    let top = crate::infopanel::on_top(app);
    if with_info && top {
        crate::infopanel::draw(app, ui);
    }
    let info_h = if with_info && !top { crate::infopanel::height(app) } else { 0.0 };
    let mut shown: Vec<ShownRow> = Vec::new();
    egui::ScrollArea::both().auto_shrink([false, false]).max_height((ui.available_height() - info_h).max(60.0)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(2.0);
        if app.cfg_bool("ShowOverviewInTree") {
            let font = tree_font(app, false);
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), tree_row_h(ui.ctx(), &font)), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TreeItem, true, t("Übersicht", "Overview")));
            icons::paint(ui.painter(), icon_in_row(r, r.left() + 6.0), Glyph::Overview, app.pal.dark);
            ui.painter().text(pos2(r.left() + 10.0 + TREE_ICON, r.center().y), Align2::LEFT_CENTER, t("Übersicht", "Overview"), font, app.pal.text);
            if resp.double_clicked() {
                app.open_tab(Box::new(crate::tabs::overview::OverviewTab::default()));
            }
        }
        // Abschnitte in ihrer Reihenfolge (`sections`), jeweils durch eine Linie getrennt. Ausgeblendet
        // fehlt ein Abschnitt ganz, auch beim Suchen.
        let favs = if app.cfg_bool("ShowFavorites") { fav_rows(app) } else { Vec::new() };
        let fav_open = !app.fav_collapsed || !app.search.trim().is_empty();
        // Steht die ausgewählte Verbindung nicht (sichtbar) im Abschnitt, gilt die Zeile im Ordner
        if app.selected_fav && !(fav_open && favs.iter().any(|r| app.selected.as_ref() == Some(&r.node))) {
            app.selected_fav = false;
        }
        // Ausgeblendeter persönlicher Bereich: eine Auswahl darin (nicht aus den Favoriten) gilt
        // nicht mehr, sonst wirkten Entf und F2 auf Unsichtbares
        if !app.cfg_bool("ShowPersonal") && !app.selected_fav && app.selected.as_ref().is_some_and(|n| node_in_personal(app, n)) {
            app.selected = None;
        }
        let mut personal: Vec<TreeRow> = Vec::new();
        if let Some(p) = app.cfg_bool("ShowPersonal").then(|| personal_section(app)).flatten() {
            collect_top(app, &p, &mut personal);
        }
        let mut team: Vec<TreeRow> = Vec::new();
        collect_rows(app, ROOT_FOLDER, 0, &mut team, &mut Vec::new());
        // Ein Gerät aus RustDesk oder der Remotehilfe gilt nur, solange sonst nichts ausgewählt ist
        if app.selected.is_some() {
            app.rustdesk.selected = None;
            app.remotehelp.selected = None;
        }
        let rustdesk = crate::rustdesk::tree::lines(app);
        crate::rustdesk::tree::drop_hidden_selection(app, &rustdesk);
        let remotehelp = crate::remotehelp::tree::lines(app);
        crate::remotehelp::tree::drop_hidden_selection(app, &remotehelp);
        let mut placed: Vec<sections::Placed> = Vec::new();
        for s in sections::order(app) {
            let rows = match s {
                Section::Favorites => &favs,
                Section::Personal => &personal,
                Section::RustDesk | Section::RemoteHelp => &Vec::new(),
                Section::Team => &team,
            };
            let own_rows = match s {
                Section::RustDesk => !rustdesk.is_empty(),
                Section::RemoteHelp => !remotehelp.is_empty(),
                _ => false,
            };
            if rows.is_empty() && !own_rows {
                continue;
            }
            if !placed.is_empty() {
                section_line(app, ui);
            }
            let top = ui.cursor().top();
            match s {
                Section::Favorites => fav_header(app, ui, fav_open),
                Section::RustDesk => crate::rustdesk::tree::draw(app, ui, &rustdesk),
                Section::RemoteHelp => crate::remotehelp::tree::draw(app, ui, &remotehelp),
                Section::Personal | Section::Team => {}
            }
            for row in rows.iter().filter(|_| fav_open || s != Section::Favorites) {
                draw_row(app, ui, row);
                shown.push((row.node.clone(), row.fav, row.depth, row.has_children, row.expanded));
            }
            placed.push(sections::Placed { section: s, rect: Rect::from_x_y_ranges(ui.clip_rect().x_range(), top..=ui.cursor().top()) });
        }
        sections::drag(app, ui, &placed);
        // freie Fläche: Kontextmenü wie auf dem Wurzelordner
        let rest = ui.allocate_response(vec2(ui.available_width(), ui.available_height().max(40.0)), Sense::click());
        if rest.clicked() {
            app.selected = None;
            app.rustdesk.selected = None;
            app.remotehelp.selected = None;
        }
        rest.context_menu(|ui| folder_menu(app, ui, ROOT_FOLDER.to_string()));
        if rest.hovered() && ui.input(|i| i.pointer.any_released()) {
            if let Some(n) = app.tree_drag.take() {
                move_node(app, n, ROOT_FOLDER);
            }
        }
    });
    if with_info && !top {
        crate::infopanel::draw(app, ui);
    }
    if ui.input(|i| i.pointer.any_released() || i.key_pressed(egui::Key::Escape)) {
        app.tree_drag = None;
    }
    tree_keys(app, ui, &shown);
}

/// Zeile im Baum, wie sie gerade steht: Eintrag, im Favoritenabschnitt, Tiefe, Kinder, aufgeklappt.
type ShownRow = (Node, bool, usize, bool, bool);

/// Pfeiltasten, Pos1 und Ende: Auswahl wandert über die sichtbaren Zeilen; links klappt zu oder geht
/// zum Ordner darüber, rechts klappt auf oder geht hinein.
fn tree_nav(app: &mut App, ui: &Ui, rows: &[ShownRow]) {
    use egui::Key;
    let Some(k) = ui.input(|i| [Key::ArrowUp, Key::ArrowDown, Key::ArrowLeft, Key::ArrowRight, Key::Home, Key::End].into_iter().find(|k| i.modifiers.is_none() && i.key_pressed(*k))) else { return };
    if rows.is_empty() {
        return;
    }
    let at = rows.iter().position(|r| r.1 == app.selected_fav && app.selected.as_ref() == Some(&r.0));
    let last = rows.len() - 1;
    let to = match (k, at) {
        (Key::Home, _) => 0,
        (Key::End, _) => last,
        (_, None) => 0,
        (Key::ArrowUp, Some(i)) => i.saturating_sub(1),
        (Key::ArrowDown, Some(i)) => (i + 1).min(last),
        (_, Some(i)) => {
            let (node, _, depth, kids, open) = &rows[i];
            let right = k == Key::ArrowRight;
            match node {
                Node::Folder(id) if *kids && *open != right => {
                    let id = id.clone();
                    return toggle_folder(app, &id);
                }
                Node::Folder(_) if right && *kids => (i + 1).min(last),
                _ if right => i,
                _ => rows[..i].iter().rposition(|r| r.2 < *depth).unwrap_or(i),
            }
        }
    };
    app.selected = Some(rows[to].0.clone());
    app.selected_fav = rows[to].1;
    app.tree_scroll = true;
}

/// Liegt der Knoten im eigenen persönlichen Bereich (der Bereich selbst eingeschlossen)?
fn node_in_personal(app: &App, n: &Node) -> bool {
    match n {
        Node::Folder(id) => app.in_personal(id),
        Node::Conn(id) => app.conn(id).is_some_and(|c| app.in_personal(&c.parent)),
    }
}

struct TreeRow {
    node: Node,
    depth: usize,
    name: String,
    icon: String,
    color: i64,
    has_children: bool,
    expanded: bool,
    /// Für die gestrichelten Linien: ist der Knoten der letzte seiner Ebene, und welche
    /// Vorfahren-Ebenen haben noch Geschwister darunter?
    last: bool,
    guides: Vec<bool>,
    target: String,
    deleted: bool,
    /// Verweis im Favoritenabschnitt (die Verbindung steht zusätzlich in ihrem Ordner)
    fav: bool,
}

/// Der eigene persönliche Bereich, wenn er im Baum einen Abschnitt bekommt: offen, nicht im
/// Papierkorb, beim Suchen nur mit Treffer.
fn personal_section(app: &App) -> Option<String> {
    let p = app.personal.as_deref()?;
    let f = app.folder(p).filter(|f| !f.deleted)?;
    (app.search.trim().is_empty() || folder_has_match(app, &f.id)).then(|| f.id.clone())
}

/// Zeilen des Favoritenabschnitts (`App::visible_favorites`), flach unter der Kopfzeile; leer:
/// kein Abschnitt.
fn fav_rows(app: &App) -> Vec<TreeRow> {
    let favs = app.visible_favorites();
    let n = favs.len();
    favs.into_iter()
        .enumerate()
        .map(|(i, c)| TreeRow {
            node: Node::Conn(c.id.clone()),
            depth: 1,
            name: c.name.clone(),
            icon: c.icon.clone(),
            color: c.color,
            has_children: false,
            expanded: false,
            last: i + 1 == n,
            guides: vec![false],
            target: c.target.clone(),
            deleted: false,
            fav: true,
        })
        .collect()
}

/// Kopfzeile "Favoriten" wie ein Ordner der obersten Ebene, aber ohne Ordnerlogik: Kästchen zum
/// Auf- und Zuklappen, Stern, Name. Kästchen oder Doppelklick klappt.
fn fav_header(app: &mut App, ui: &mut Ui, open: bool) {
    let pal = app.pal;
    let font = tree_font(app, false);
    let row_h = tree_row_h(ui.ctx(), &font);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
    let painter = ui.painter().clone();
    let line_col = pal.tree_line;
    let bx = (rect.left() + 12.0).round() + 0.5;
    let cy = rect.center().y.round() + 0.5;
    dotted_h(&painter, bx, bx + 10.0, cy, line_col);
    let b = Rect::from_center_size(pos2(bx, cy), vec2(9.0, 9.0));
    painter.rect(b, 0.0, pal.tree_bg, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    painter.line_segment([pos2(b.left() + 2.0, cy), pos2(b.right() - 2.0, cy)], Stroke::new(1.0, pal.text));
    if !open {
        painter.line_segment([pos2(bx, b.top() + 2.0), pos2(bx, b.bottom() - 2.0)], Stroke::new(1.0, pal.text));
    }
    let toggle = ui.interact(b.expand(2.0), ui.scope_id().with("fav_exp"), Sense::click());
    ui_util::name_button(&toggle, &fold_name(open, t("Favoriten", "Favorites")));
    let toggle = toggle.clicked();
    let icon_rect = icon_in_row(rect, bx + 10.0);
    icons::paint(&painter, icon_rect, Glyph::Star, pal.dark);
    let label = t("Favoriten", "Favorites");
    let galley = painter.layout_no_wrap(label.to_string(), font.clone(), pal.text);
    let tx = icon_rect.right() + 3.0;
    let text_rect = Rect::from_min_size(pos2(tx - 1.0, rect.top()), vec2(galley.size().x + 3.0, row_h));
    painter.text(pos2(tx + 1.0, rect.center().y), Align2::LEFT_CENTER, label, font, pal.text);
    let resp = ui.interact(text_rect.union(icon_rect), ui.scope_id().with("fav_head"), Sense::click_and_drag());
    sections::grab(app, &resp, Section::Favorites);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TreeItem, true, label));
    if toggle || resp.double_clicked() {
        app.fav_collapsed = !app.fav_collapsed;
        // Wie bei Ordnern (`toggle_folder`): gemerkt nur mit "Ordnerzustand speichern"
        if app.cfg_bool("RestoreFolderState") {
            app.db.set_folder_expanded(crate::app::FAV_COLLAPSED, app.fav_collapsed);
        }
    }
}

/// Trennlinie zwischen den Abschnitten des Baums (Favoriten, persönlicher Bereich, Team-Baum).
fn section_line(app: &App, ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
    let y = r.center().y.round() + 0.5;
    ui.painter().hline((r.left() + 4.0)..=(r.right() - 4.0), y, Stroke::new(1.0, app.pal.border));
}

/// Ordner der obersten Ebene (Wurzel "Verbindungen" oder der persönliche Bereich) samt Inhalt.
fn collect_top(app: &App, id: &str, rows: &mut Vec<TreeRow>) {
    let searching = !app.search.trim().is_empty();
    let Some(top) = app.folder(id) else { return };
    let (fs, cs) = app.children(id);
    // Im Team-Baum steht der persönliche Bereich nicht noch einmal
    let has_children = fs.iter().any(|f| !app.is_personal_root(&f.id)) || !cs.is_empty();
    rows.push(TreeRow {
        node: Node::Folder(top.id.clone()),
        depth: 0,
        name: top.title().to_string(),
        icon: top.icon.clone(),
        color: top.color.unwrap_or_black(),
        has_children,
        expanded: top.expanded || searching,
        last: true,
        guides: Vec::new(),
        target: String::new(),
        deleted: false,
        fav: false,
    });
    if top.expanded || searching {
        let mut guides = vec![false];
        collect_rows(app, id, 1, rows, &mut guides);
    }
}

fn collect_rows(app: &App, folder_id: &str, depth: usize, rows: &mut Vec<TreeRow>, guides: &mut Vec<bool>) {
    let searching = !app.search.trim().is_empty();
    if depth == 0 {
        collect_top(app, folder_id, rows);
        return;
    }
    let (fs, cs) = app.children(folder_id);
    let fs: Vec<&Folder> = fs.into_iter().filter(|f| !app.is_personal_root(&f.id) && (!searching || folder_has_match(app, &f.id))).collect();
    let cs: Vec<&Connection> = cs.into_iter().filter(|c| matches_search(app, c)).collect();
    let total = fs.len() + cs.len();
    let mut i = 0;
    for f in fs {
        i += 1;
        let last = i == total;
        let (cf, cc) = app.children(&f.id);
        let expanded = f.expanded || searching;
        rows.push(TreeRow {
            node: Node::Folder(f.id.clone()),
            depth,
            name: f.title().to_string(),
            icon: f.icon.clone(),
            color: f.color,
            has_children: !cf.is_empty() || !cc.is_empty(),
            expanded,
            last,
            guides: guides.clone(),
            target: String::new(),
            deleted: f.deleted,
            fav: false,
        });
        if expanded {
            guides.push(!last);
            collect_rows(app, &f.id, depth + 1, rows, guides);
            guides.pop();
        }
    }
    for c in cs {
        i += 1;
        rows.push(TreeRow {
            node: Node::Conn(c.id.clone()),
            depth,
            name: c.name.clone(),
            icon: c.icon.clone(),
            color: c.color,
            has_children: false,
            expanded: false,
            last: i == total,
            guides: guides.clone(),
            target: c.target.clone(),
            deleted: c.deleted,
            fav: false,
        });
    }
}

trait UnwrapBlack {
    fn unwrap_or_black(self) -> i64;
}
impl UnwrapBlack for i64 {
    fn unwrap_or_black(self) -> i64 {
        self
    }
}

/// Punktlinie wie im WinForms-Baum: einzelne Pixel im Abstand von 2, auf ganze Pixel gelegt.
/// Als Dreiecksnetz ohne Kantenglättung, sonst verschwinden die 1-px-Punkte.
/// Name des Plus- oder Minuszeichens vor `name` für Bildschirmleser.
pub(crate) fn fold_name(open: bool, name: &str) -> String {
    if open { crate::i18n::tf("{} zuklappen", "Collapse {}", &[name]) } else { crate::i18n::tf("{} aufklappen", "Expand {}", &[name]) }
}

fn dots(p: &egui::Painter, pts: impl Iterator<Item = (f32, f32)>, c: Color32) {
    let mut mesh = egui::Mesh::default();
    for (x, y) in pts {
        mesh.add_colored_rect(Rect::from_min_size(pos2(x, y), vec2(1.0, 1.0)), c);
    }
    if !mesh.is_empty() {
        p.add(egui::Shape::mesh(mesh));
    }
}

fn even(v: f32) -> f32 {
    let v = v.floor();
    if (v as i32) % 2 != 0 { v + 1.0 } else { v }
}

pub(crate) fn dotted_v(p: &egui::Painter, x: f32, y0: f32, y1: f32, c: Color32) {
    let x = x.floor();
    let start = even(y0);
    let n = ((y1 - start) / 2.0).ceil().max(0.0) as usize;
    dots(p, (0..n).map(|i| (x, start + i as f32 * 2.0)), c);
}

pub(crate) fn dotted_h(p: &egui::Painter, x0: f32, x1: f32, y: f32, c: Color32) {
    let y = y.floor();
    let start = even(x0);
    let n = ((x1 - start) / 2.0).ceil().max(0.0) as usize;
    dots(p, (0..n).map(|i| (start + i as f32 * 2.0, y)), c);
}

/// Platz des Symbols in einer Baumzeile: mittig, auf ganzen Pixeln.
pub(crate) fn icon_in_row(row: Rect, x: f32) -> Rect {
    Rect::from_min_size(pos2(x, row.top() + ((row.height() - TREE_ICON) / 2.0).floor()), Vec2::splat(TREE_ICON))
}

fn draw_row(app: &mut App, ui: &mut Ui, row: &TreeRow) {
    let pal = app.pal;
    let full_w = ui.available_width();
    // Höhe der normalen Schrift auch für fette Zeilen, damit der Baum beim Verbinden nicht springt
    let row_h = tree_row_h(ui.ctx(), &tree_font(app, false));
    let (rect, _) = ui.allocate_exact_size(vec2(full_w, row_h), Sense::hover());
    let current = row.fav == app.selected_fav && app.selected.as_ref() == Some(&row.node);
    if app.tree_scroll && current {
        app.tree_scroll = false;
        ui.scroll_to_rect(rect, None);
    }
    // Außerhalb des Sichtbaren nichts zeichnen (große Bäume); das Feld zum Umbenennen immer, es rückt
    // sich selbst ins Bild
    if !ui.is_rect_visible(rect) && !app.rename.as_ref().is_some_and(|(n, _)| n == &row.node) {
        return;
    }
    let painter = ui.painter().clone();
    let line_col = pal.tree_line;
    let x0 = rect.left() + 6.0;
    let box_cx = |d: usize| x0 + d as f32 * INDENT + 6.0;
    let cy = rect.center().y.round() + 0.5;
    // Linien
    for (lvl, cont) in row.guides.iter().enumerate() {
        if *cont {
            dotted_v(&painter, box_cx(lvl).round() + 0.5, rect.top(), rect.bottom(), line_col);
        }
    }
    let bx = box_cx(row.depth).round() + 0.5;
    if row.depth > 0 {
        dotted_v(&painter, bx, rect.top(), if row.last { cy } else { rect.bottom() }, line_col);
    }
    dotted_h(&painter, bx, bx + 10.0, cy, line_col);
    if row.has_children {
        let b = Rect::from_center_size(pos2(bx, cy), vec2(9.0, 9.0));
        painter.rect(b, 0.0, pal.tree_bg, Stroke::new(1.0, pal.border), StrokeKind::Inside);
        painter.line_segment([pos2(b.left() + 2.0, cy), pos2(b.right() - 2.0, cy)], Stroke::new(1.0, pal.text));
        if !row.expanded {
            painter.line_segment([pos2(bx, b.top() + 2.0), pos2(bx, b.bottom() - 2.0)], Stroke::new(1.0, pal.text));
        }
        let hit = ui.interact(b.expand(2.0), ui.id().with(("exp", node_key(&row.node), row.fav)), Sense::click());
        ui_util::name_button(&hit, &fold_name(row.expanded, &row.name));
        if hit.clicked() {
            if let Node::Folder(id) = &row.node {
                toggle_folder(app, id);
            }
        }
    }
    // Häkchen (Wurzelmenü "Checkboxen")
    let mut ix = bx + 10.0;
    if app.tree_checkboxes && row.depth > 0 && !row.fav {
        let key = match &row.node {
            Node::Conn(id) | Node::Folder(id) => id.clone(),
        };
        let b = Rect::from_min_size(pos2(ix, rect.top() + ((row_h - 12.0) / 2.0).floor()), vec2(12.0, 12.0));
        let on = app.checked.contains(&key);
        painter.rect(b, 1.0, pal.input_bg, Stroke::new(1.0, pal.border), StrokeKind::Inside);
        if on {
            painter.line_segment([b.left_center() + vec2(2.0, 0.0), b.center_bottom() + vec2(0.0, -2.5)], Stroke::new(1.5, pal.accent));
            painter.line_segment([b.center_bottom() + vec2(0.0, -2.5), b.right_top() + vec2(-2.0, 2.5)], Stroke::new(1.5, pal.accent));
        }
        let hit = ui.interact(b, ui.id().with(("chk", node_key(&row.node))), Sense::click());
        hit.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, crate::i18n::tf("{} ankreuzen", "Check {}", &[&row.name])));
        if hit.clicked() {
            check_rec(app, &row.node, !on);
        }
        ix += 15.0;
    }
    // Symbol
    let icon_rect = icon_in_row(rect, ix);
    let icon_id = if row.deleted {
        if matches!(row.node, Node::Folder(_)) { crate::icons::ICON_EXTRA3 } else { crate::icons::ICON_EXTRA4 }
    } else {
        row.icon.as_str()
    };
    let personal_root = matches!(&row.node, Node::Folder(id) if app.is_personal_root(id));
    if personal_root {
        icons::paint(&painter, icon_rect, Glyph::User, pal.dark);
    } else {
        icons::paint_icon_id(ui, icon_rect, icon_id, &app.icon_tex, pal.dark);
    }
    let connected = matches!(&row.node, Node::Conn(id) if app.is_connected(id));
    if connected {
        // kleines Verbunden-Symbol unten rechts
        painter.circle_filled(icon_rect.right_bottom() + vec2(-3.0, -3.0), 3.0, Color32::from_rgb(0xf2, 0xc1, 0x2e));
    }
    let ping = match &row.node {
        Node::Conn(id) => app.ping_results.get(id).copied(),
        _ => None,
    };
    if let Some(r) = ping {
        // Punkt oder Kreuz, damit es auch ohne Rot und Grün zu unterscheiden ist
        let (mark, c) = if r.is_some() { (ui_util::Mark::On, Color32::from_rgb(0x3c, 0xa5, 0x3c)) } else { (ui_util::Mark::Bad, Color32::from_rgb(0xd9, 0x3b, 0x3b)) };
        ui_util::paint_mark(&painter, icon_rect.left_bottom() + vec2(3.0, -3.0), if r.is_some() { 2.5 } else { 3.5 }, mark, c);
    }
    // Dasselbe in Worten: beim Zeigen darauf und für Bildschirmleser
    let mut state: Vec<String> = Vec::new();
    if connected {
        state.push(t("Verbunden", "Connected").into());
    }
    match ping {
        Some(Some(ms)) => state.push(crate::i18n::tf("Erreichbar, {} ms", "Reachable, {} ms", &[&ms.to_string()])),
        Some(None) => state.push(t("Nicht erreichbar", "Unreachable").into()),
        None => {}
    }
    let state = state.join(", ");
    // Text
    let mut text = row.name.clone();
    if app.cfg_bool("ShowTargetInTree") && !row.target.is_empty() {
        text = format!("{} / {}", row.name, row.target);
    }
    if row.deleted {
        text = format!("[{text}]");
    }
    // Offene Verbindungen farbig und fett, ohne Unterstrich
    let font = tree_font(app, connected);
    let galley = painter.layout_no_wrap(text.clone(), font.clone(), pal.text);
    let tx = ix + TREE_ICON + 3.0;
    let text_rect = Rect::from_min_size(pos2(tx - 1.0, rect.top()), vec2(galley.size().x + 3.0, row_h));
    // Steht die Verbindung auch in den Favoriten, gilt die Zeile, die angeklickt wurde
    let primary = row.fav == app.selected_fav;
    let selected = primary && app.selected.as_ref() == Some(&row.node);
    let resp = ui.interact(text_rect.union(icon_rect), ui.id().with(("row", node_key(&row.node), row.fav)), Sense::click_and_drag());
    {
        let name = row.name.clone();
        resp.widget_info(move || egui::WidgetInfo::labeled(egui::Role::TreeItem, true, &name));
        if !state.is_empty() {
            ui.ctx().accesskit_node_builder(resp.id, |n| n.set_description(state.as_str()));
        }
    }
    let custom = ui_util::color_from_argb(row.color);
    let mut col = if custom == Color32::BLACK { pal.text } else { custom };
    if selected {
        painter.rect_filled(text_rect, 0.0, pal.select);
        col = pal.select_text;
    } else if row.deleted {
        col = pal.text_weak;
    } else if connected {
        col = pal.link;
    }
    if let Some((n, buf)) = app.rename.as_mut().filter(|_| primary) {
        if n == &row.node {
            let r = ui.put(Rect::from_min_size(text_rect.min, vec2((full_w - tx).max(80.0), row_h)), egui::TextEdit::singleline(buf).font(font.clone()));
            if r.lost_focus() {
                let (n, name) = app.rename.take().unwrap_or((Node::Folder(String::new()), String::new()));
                // Die Taste gehört dem Feld: sonst verbände Enter gleich danach die Zeile (`tree_keys`)
                ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
                if !ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                    rename_node(app, &n, name.trim());
                }
            } else if !r.has_focus() {
                r.request_focus();
                r.scroll_to_me(None);
            }
            return;
        }
    }
    painter.text(pos2(tx + 1.0, rect.center().y), Align2::LEFT_CENTER, &text, font, col);
    if let Node::Folder(id) = &row.node {
        // Der persönliche Bereich ist auch geschützt, zeigt aber kein Schloss
        if app.is_protected(id) && !personal_root {
            let lock = Rect::from_min_size(pos2(tx + galley.size().x + 6.0, rect.center().y - 5.5), vec2(11.0, 11.0));
            icons::paint(&painter, lock, Glyph::Lock, pal.dark);
            ui.interact(lock.expand(2.0), ui.scope_id().with(("lock", node_key(&row.node))), Sense::hover())
                .on_hover_text(t("Geschützter Ordner: nur für freigegebene Benutzer sichtbar", "Protected folder: visible only to users it is shared with"));
        }
    }
    // Die Wurzel und der eigene persönliche Bereich sind Kopfzeilen: sie ziehen ihren Abschnitt
    let head = match &row.node {
        Node::Folder(id) if id == ROOT_FOLDER => Some(Section::Team),
        Node::Folder(id) if app.personal.as_ref() == Some(id) => Some(Section::Personal),
        _ => None,
    };
    if let Some(s) = head {
        sections::grab(app, &resp, s);
    }
    // Verschieben nur, wer den Eintrag ändern darf; der persönliche Bereich selbst bleibt. Aus
    // dem Favoritenabschnitt und in ihn hinein nie
    if resp.drag_started() && head.is_none() && !row.fav && node_editable(app, &row.node) && !matches!(&row.node, Node::Folder(id) if app.is_personal_root(id)) {
        app.tree_drag = Some(row.node.clone());
    }
    if let Some(dragged) = app.tree_drag.clone().filter(|_| !row.fav) {
        if resp.contains_pointer() && dragged != row.node {
            painter.rect_stroke(text_rect.expand(1.0), 0.0, Stroke::new(1.0, pal.accent), StrokeKind::Inside);
            if ui.input(|i| i.pointer.any_released()) {
                let target_folder = match &row.node {
                    Node::Folder(id) => id.clone(),
                    Node::Conn(id) => app.conn(id).map(|c| c.parent.clone()).unwrap_or_else(|| ROOT_FOLDER.into()),
                };
                app.tree_drag = None;
                move_node(app, dragged, &target_folder);
            }
        }
    }
    if resp.clicked() || resp.secondary_clicked() {
        app.selected = Some(row.node.clone());
        app.selected_fav = row.fav;
    }
    // Einfacher Linksklick auf eine offene Verbindung zeigt sie (Tab oder eigenes Fenster); Pfeiltasten wechseln nicht
    if resp.clicked() && connected {
        if let Node::Conn(id) = &row.node {
            let id = id.clone();
            app.show_connection(&id);
        }
    }
    if resp.double_clicked() {
        match &row.node {
            Node::Conn(id) => {
                let id = id.clone();
                app.connect(&id, None);
            }
            Node::Folder(id) => {
                let id = id.clone();
                toggle_folder(app, &id);
            }
        }
    }
    // Bildschirmfoto (`REMOTEJECT_DIALOG=connmenu`): Kontextmenü dieses Eintrags offen halten
    if primary && app.shot_menu.as_ref() == Some(&row.node) {
        let popup = egui::Popup::menu(&resp).open(true).at_position(text_rect.right_center());
        match &row.node {
            Node::Conn(id) => {
                let id = id.clone();
                popup.show(|ui| conn_menu(app, ui, &id));
            }
            Node::Folder(id) => {
                let id = id.clone();
                popup.show(|ui| folder_menu(app, ui, id));
            }
        }
        return;
    }
    if let Node::Conn(id) = &row.node {
        let tip: Vec<&str> = [row.target.as_str(), state.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
        if !tip.is_empty() {
            let _ = resp.clone().on_hover_text(tip.join("\n"));
        }
        let id = id.clone();
        resp.context_menu(|ui| conn_menu(app, ui, &id));
    } else if let Node::Folder(id) = &row.node {
        let id = id.clone();
        if personal_root {
            let _ = resp.clone().on_hover_text(t(
                "Persönlicher Bereich: nur du siehst ihn, auch Administratoren nicht. Mit einem Notfallschlüssel kann die Firma ihn nach dem Sperren deines Kontos übernehmen.",
                "Personal area: only you can see it, administrators cannot either. With an emergency key the company can take it over after your account is blocked.",
            ));
        }
        resp.context_menu(|ui| folder_menu(app, ui, id));
    }
}

/// Häkchen setzen oder nehmen, bei Ordnern mit allem darunter.
fn check_rec(app: &mut App, n: &Node, on: bool) {
    let id = match n {
        Node::Conn(id) | Node::Folder(id) => id.clone(),
    };
    if let Node::Folder(_) = n {
        let (fs, cs) = app.children(&id);
        let below: Vec<Node> = fs.iter().map(|f| Node::Folder(f.id.clone())).chain(cs.iter().map(|c| Node::Conn(c.id.clone()))).collect();
        for x in below {
            check_rec(app, &x, on);
        }
    }
    if on {
        app.checked.insert(id);
    } else {
        app.checked.remove(&id);
    }
}

fn node_key(n: &Node) -> String {
    match n {
        Node::Folder(id) => format!("f{id}"),
        Node::Conn(id) => format!("c{id}"),
    }
}

fn toggle_folder(app: &mut App, id: &str) {
    let save = app.cfg_bool("RestoreFolderState");
    if let Some(f) = app.folder_mut(id) {
        f.expanded = !f.expanded;
        let (fid, e) = (f.id.clone(), f.expanded);
        if save {
            app.db.set_folder_expanded(&fid, e);
        }
    }
}

fn rename_node(app: &mut App, n: &Node, name: &str) {
    if name.is_empty() {
        return;
    }
    if app.node_name(n) == name {
        return;
    }
    let (n, name) = (n.clone(), name.to_string());
    app.save_later(
        &app.node_name(&n),
        move |app| {
            let refused = rename_refusal(app, &n).map(|why| if why.is_empty() { crate::dbfile::rings::read_only() } else { why });
            match &n {
                Node::Conn(id) => {
                    let mut c = app.conn(id).cloned().ok_or_else(crate::dbfile::merge::gone_text)?;
                    refused.map_or(Ok(()), Err)?;
                    c.name = name;
                    app.save_conn(c);
                }
                Node::Folder(id) => {
                    let mut f = app.folder(id).cloned().ok_or_else(crate::dbfile::merge::gone_text)?;
                    refused.map_or(Ok(()), Err)?;
                    f.name = name;
                    app.save_folder(f);
                }
            }
            Ok(())
        },
        |app, r| {
            app.saved_ok(r);
        },
    );
}

/// Ziehen im Baum: über `FileOps::move_connection`/`move_folder`, damit beim Wechsel in einen
/// anderen Bereich alles neu versiegelt wird und eigene Zugangsdaten mitziehen. Zwischen Team und
/// persönlichem Bereich nie (`area_move_refusal`).
pub(crate) fn move_node(app: &mut App, n: Node, target_folder: &str) {
    if !may_touch(app, target_folder) && !node_place(app, &n).is_some_and(|p| may_touch(app, &p)) {
        return;
    }
    if let Some(why) = move_refusal(app, &n, target_folder) {
        return app.error(t("Verschieben", "Move"), &why);
    }
    if !moves(app, &n, target_folder) {
        return;
    }
    let (target, open) = (target_folder.to_string(), target_folder.to_string());
    app.save_later(
        &app.node_name(&n),
        move |app| {
            if node_place(app, &n).is_none() || app.folder(&target).is_none() || matches!(&n, Node::Folder(id) if app.folder(id).is_none()) {
                return Err(crate::dbfile::merge::gone_text().into());
            }
            if let Some(why) = move_refusal(app, &n, &target) {
                return Err(why.into());
            }
            if !moves(app, &n, &target) {
                return Ok(Vec::new());
            }
            let dropped = match &n {
                Node::Conn(id) => {
                    let sort = app.conn(id).map(|c| c.sorting).unwrap_or_default();
                    app.db.file().map(|f| f.move_connection(id, &target, sort))
                }
                Node::Folder(id) => {
                    let sort = app.folder(id).map(|f| f.sorting).unwrap_or_default();
                    app.db.file().map(|f| f.move_folder(id, &target, sort))
                }
            }
            .unwrap_or_else(|| Ok(Vec::new()))?;
            app.reload_all();
            Ok(dropped)
        },
        move |app, r| {
            if let Some(dropped) = app.saved_ok(r) {
                dropped_note(app, &dropped);
                if let Some(f) = app.folder_mut(&open) {
                    f.expanded = true;
                }
            }
        },
    );
}

/// Ist das Ziel ein anderer Ordner als bisher (und nicht der Ordner selbst oder einer darunter)?
fn moves(app: &App, n: &Node, target: &str) -> bool {
    match n {
        Node::Conn(id) => app.conn(id).is_some_and(|c| !same_id(&c.parent, target)),
        Node::Folder(id) => !(same_id(id, target) || same_id(id, ROOT_FOLDER) || app.is_descendant(target, id)) && app.folder(id).is_some_and(|f| !same_id(&f.parent, target)),
    }
}

/// Warum sich der Eintrag nicht nach `target` verschieben lässt, mit Meldung.
fn move_refusal(app: &App, n: &Node, target: &str) -> Option<String> {
    if let Some(why) = area_move_refusal(app, n, target) {
        return Some(why);
    }
    if !node_editable(app, n) || !app.can_edit_in(target) {
        return Some(crate::dbfile::rings::read_only());
    }
    app.folder(target).is_some_and(|f| f.deleted).then(|| t("Der Zielordner liegt im Papierkorb.", "The target folder is in the recycle bin.").into())
}

/// Ordner, an dem ein Eintrag hängt: für einen Ordner er selbst, für eine Verbindung ihr Ordner.
fn node_place(app: &App, n: &Node) -> Option<String> {
    match n {
        Node::Conn(id) => app.conn(id).map(|c| c.parent.clone()),
        Node::Folder(id) => Some(id.clone()),
    }
}

/// Darf das Konto an dieser Stelle überhaupt etwas ändern (Rolle, nicht offline)? Leser nur im
/// eigenen persönlichen Bereich. Ohne das bleibt Schreibendes still aus; Ring und "darf ändern"
/// prüft `can_edit_in` mit Meldung.
fn may_touch(app: &App, folder: &str) -> bool {
    app.can_edit() || (app.in_personal(folder) && app.can_edit_in(folder))
}

/// Warum der Eintrag nicht nach `target` verschoben wird: nie zwischen Team und persönlichem
/// Bereich, und der Bereich selbst bleibt, wo er ist. `None`: Sache des Speichers.
fn area_move_refusal(app: &App, n: &Node, target: &str) -> Option<String> {
    use crate::dbfile::personal::{area_fixed, area_stays, team_into_area};
    let place = node_place(app, n)?;
    if matches!(n, Node::Folder(id) if app.is_personal_root(id)) {
        // An derselben Stelle ablegen ist kein Verschieben
        let parent = app.folder(&place).map(|f| f.parent.clone()).unwrap_or_default();
        return (!same_id(&parent, target)).then(area_fixed);
    }
    match (app.in_personal(&place), app.in_personal(target)) {
        (false, true) => Some(team_into_area()),
        (true, false) => Some(area_stays()),
        _ => None,
    }
}

/// Meldung über Zuordnungen, die beim Verschieben oder Kopieren außerhalb ihres Bereichs lagen.
fn dropped_note(app: &mut App, names: &[String]) {
    if names.is_empty() {
        return;
    }
    app.info(
        t("Zuordnungen entfernt", "Assignments removed"),
        &crate::i18n::tf(
            "Diese Anmeldedaten oder Einstellungen gehören zu einem anderen Bereich und sind am neuen Ort nicht mehr zugeordnet: {}",
            "These credentials or settings belong to another scope and are no longer assigned at the new place: {}",
            &[&names.join(", ")],
        ),
    );
}

/// Sortieren: Eintrag mit dem Nachbarn tauschen (Strg+Hoch / Strg+Runter). Schaltet auf manuelle Sortierung.
pub fn move_in_order(app: &mut App, n: &Node, up: bool) {
    // Vor dem ersten Speichern: jeder Eintrag, dessen Sortierwert sich ändert, muss sich ändern
    // lassen, sonst bliebe eine halbe Reihenfolge stehen
    match order_refusal(app, n, up) {
        None => {}
        Some(why) if why.is_empty() => return,
        Some(why) => return app.error(t("Sortieren", "Sort"), &why),
    }
    if app.cfg_str("TreeSortingMode") != "ManualSorting" {
        app.info(t("Sortieren", "Sort"), t("Funktion nur bei Manueller Sortierung verfügbar!", "Only available with manual sorting!"));
        return;
    }
    let n = n.clone();
    app.save_later(
        &app.node_name(&n),
        move |app| {
            if node_place(app, &n).is_none() {
                return Err(crate::dbfile::merge::gone_text().into());
            }
            if let Some(why) = order_refusal(app, &n, up) {
                return Err(if why.is_empty() { crate::dbfile::rings::read_only().into() } else { why.into() });
            }
            for (node, k) in order_changes(app, &n, up) {
                match node {
                    Node::Conn(id) => {
                        if let Some(mut c) = app.conn(&id).cloned() {
                            c.sorting = k;
                            app.save_conn(c);
                        }
                    }
                    Node::Folder(id) => {
                        if let Some(mut f) = app.folder(&id).cloned() {
                            f.sorting = k;
                            app.save_folder(f);
                        }
                    }
                }
            }
            Ok(())
        },
        |app, r| {
            app.saved_ok(r);
        },
    );
}

/// Tausch mit dem Nachbarn (nach oben oder unten): die Geschwister mit neuem Sortierwert, nur die,
/// deren Wert sich ändert. Ohne Nachbarn leer.
fn order_changes(app: &App, n: &Node, up: bool) -> Vec<(Node, i64)> {
    let parent = match n {
        Node::Conn(id) => app.conn(id).map(|c| c.parent.clone()),
        Node::Folder(id) => app.folder(id).map(|f| f.parent.clone()),
    };
    let Some(parent) = parent else { return Vec::new() };
    let (fs, cs) = app.children(&parent);
    // Der persönliche Bereich steht für sich, die Team-Ordner daneben sortieren ohne ihn
    let mut list: Vec<(Node, i64)> = match n {
        Node::Conn(_) => cs.iter().map(|c| (Node::Conn(c.id.clone()), c.sorting)).collect(),
        Node::Folder(_) => fs.iter().filter(|f| !app.is_personal_root(&f.id)).map(|f| (Node::Folder(f.id.clone()), f.sorting)).collect(),
    };
    let key = node_key(n).to_lowercase();
    let Some(i) = list.iter().position(|x| node_key(&x.0).to_lowercase() == key) else { return Vec::new() };
    let j = if up { i.checked_sub(1) } else { (i + 1 < list.len()).then_some(i + 1) };
    let Some(j) = j else { return Vec::new() };
    list.swap(i, j);
    list.into_iter().enumerate().filter(|(k, x)| x.1 != *k as i64).map(|(k, x)| (x.0, k as i64)).collect()
}

/// Warum sich der Eintrag nicht nach oben/unten schieben lässt, `None`: es geht. Leer, wenn das
/// Konto ohnehin nichts ändern darf (nur ausgegraut); der persönliche Bereich selbst bleibt; sonst
/// der Ordnertext, wenn der Eintrag oder ein Geschwister, dessen Sortierwert sich ändern müsste,
/// nur lesbar ist.
pub(crate) fn order_refusal(app: &App, n: &Node, up: bool) -> Option<String> {
    if matches!(n, Node::Folder(id) if app.is_personal_root(id)) {
        return Some(crate::dbfile::personal::area_fixed());
    }
    if !node_place(app, n).is_some_and(|p| may_touch(app, &p)) {
        return Some(String::new());
    }
    let changes = order_changes(app, n, up);
    let blocked = !node_editable(app, n) || changes.iter().any(|(x, _)| !node_editable(app, x));
    blocked.then(crate::dbfile::rings::read_only)
}

/// Tasten des Baums, nur wenn er den Fokus hat (`App::tree_focus`): nicht in Textfeldern, nicht
/// in einer Sitzung (die bekommt die Tasten selbst), nicht bei offenem Dialog.
fn tree_keys(app: &mut App, ui: &mut Ui, shown: &[ShownRow]) {
    if !app.tree_focus || ui.ctx().egui_wants_keyboard_input() || !app.dialogs.is_empty() || !app.new_dialogs.is_empty() || view_captures_keys(app) {
        return;
    }
    // Strg+C und Strg+V kommen von egui-winit als Kopier- und Einfügewunsch, nicht als Taste
    let (copy, paste, dup, undo, up, down, del, enter, f2) = ui.input(|i| {
        // Strg allein, nach den Umschaltern des Tastenereignisses selbst
        let ctrl = |k: egui::Key| i.events.iter().any(|e| matches!(e, egui::Event::Key { key, pressed: true, modifiers: m, .. } if *key == k && m.ctrl && !m.alt && !m.shift));
        (
            ctrl(egui::Key::C) || i.events.iter().any(|e| matches!(e, egui::Event::Copy)),
            ctrl(egui::Key::V) || i.events.iter().any(|e| matches!(e, egui::Event::Paste(_) | egui::Event::PasteImage(_))),
            ctrl(egui::Key::D),
            ctrl(egui::Key::Z),
            i.modifiers.ctrl && i.key_pressed(egui::Key::ArrowUp),
            i.modifiers.ctrl && i.key_pressed(egui::Key::ArrowDown),
            i.modifiers.is_none() && i.key_pressed(egui::Key::Delete),
            i.key_pressed(egui::Key::Enter),
            i.key_pressed(egui::Key::F2),
        )
    });
    // Markiertes RustDesk-Gerät: nur Enter wirkt, Einfügen landete sonst in der Wurzel
    if let Some((book, id)) = app.rustdesk.selected.clone().filter(|_| app.selected.is_none()) {
        if enter {
            crate::rustdesk::connect(app, &book, &id, crate::rustdesk::Kind::Control);
        }
        return;
    }
    // Ebenso ein PC der Remotehilfe
    if let Some(name) = app.remotehelp.selected.clone().filter(|_| app.selected.is_none()) {
        if enter {
            crate::remotehelp::connect(app, &name);
        }
        return;
    }
    if paste {
        let folder = selected_folder(app);
        paste_into(app, &folder);
        return;
    }
    if undo {
        app.undo_last_delete();
        return;
    }
    tree_nav(app, ui, shown);
    let Some(sel) = selected_node(app) else { return };
    if copy {
        if let Node::Conn(id) = &sel {
            app.clipboard_conn = Some(id.clone());
        }
    }
    if dup {
        if let Node::Conn(id) = &sel {
            duplicate(app, id);
        }
        return;
    }
    // Nicht aus dem Favoritenabschnitt: der ist nach Namen sortiert, sichtbar täte sich nichts
    if (up || down) && !app.selected_fav {
        move_in_order(app, &sel, up);
    }
    if del {
        confirm_delete(app, sel.clone());
    }
    if enter {
        if let Node::Conn(id) = &sel {
            let id = id.clone();
            app.connect(&id, None);
        }
    }
    if f2 {
        start_rename(app, sel);
    }
}

/// Darf das Konto den Eintrag ändern (umbenennen, sortieren, ziehen, Verbindung löschen)? Für eine
/// Verbindung zählt ihr Ordner, für einen Ordner er selbst.
fn node_editable(app: &App, n: &Node) -> bool {
    match n {
        Node::Conn(id) => app.conn(id).is_some_and(|c| app.can_edit_in(&c.parent)),
        Node::Folder(id) => app.can_edit_in(id),
    }
}

/// Warum sich der Eintrag nicht löschen lässt, `None`: es geht. Leer, wenn das Konto ohnehin
/// nichts ändern darf (Leser außerhalb des eigenen Bereichs, offline) oder es die Wurzel ist: dann
/// nur ausgegraut, ohne Meldung. Der persönliche Bereich selbst bleibt.
pub(crate) fn delete_refusal(app: &App, n: &Node) -> Option<String> {
    if matches!(n, Node::Folder(id) if app.is_personal_root(id)) {
        return Some(crate::dbfile::personal::area_fixed());
    }
    if !node_place(app, n).is_some_and(|p| may_touch(app, &p)) || matches!(n, Node::Folder(id) if same_id(id, ROOT_FOLDER)) {
        return Some(String::new());
    }
    match n {
        // Auch jeder Ordner darunter muss sich ändern lassen
        Node::Folder(id) => app.db.file().and_then(|f| f.check_delete_folder(id).err()).map(String::from),
        Node::Conn(_) => (!node_editable(app, n)).then(crate::dbfile::rings::read_only),
    }
}

pub(crate) fn confirm_delete(app: &mut App, n: Node) {
    match delete_refusal(app, &n) {
        None => {}
        Some(why) if why.is_empty() => return,
        Some(why) => return app.error(t("Löschen", "Delete"), &why),
    }
    let text = crate::i18n::tf(
        "{} löschen?\n\nZurückholen geht mit Strg+Z, später über Bearbeiten > Einträge wiederherstellen.",
        "Delete {}?\n\nCtrl+Z brings it back, later use Edit > Restore entries.",
        &[&app.describe(&n)],
    );
    let seen = app.live_below(&n);
    app.ask(t("Löschen", "Delete"), &text, Box::new(move |app: &mut App| app.delete_undoable(&n, seen)));
}

// ---------------------------------------------------------------------------
// Kontextmenüs

fn conn_menu(app: &mut App, ui: &mut Ui, id: &str) {
    ui.set_min_width(170.0);
    let Some(c) = app.conn(id).cloned() else { return };
    // Ohne Recht (auch nur lesend im Ordner der Verbindung) ist alles Schreibende aus,
    // "Bearbeiten" zeigt nur an
    let edit = app.can_edit_in(&c.parent);
    if app.restore_mode && c.deleted {
        if mi_enabled(ui, Glyph::Refresh, t("Wiederherstellen", "Restore"), edit) {
            restore_node(app, &Node::Conn(id.to_string()));
        }
        return;
    }
    let connected = app.is_connected(id);
    if mi(ui, Glyph::Connect, t("Verbinden", "Connect")) {
        app.connect(id, None);
    }
    submenu(ui, Glyph::Users, t("Verbinden mit", "Connect as"), true, |ui| {
        ui.set_min_width(200.0);
        // Nur Gruppeneinträge aus dem Bereich der Verbindung, mit Bereich am Namen
        let profiles: Vec<SettingProfile> = app.profiles.iter().filter(|x| x.is_group && x.protocol == c.protocol && app.in_scope(&x.scope, &c.parent)).cloned().collect();
        let creds: Vec<Credential> = app.creds.iter().filter(|x| x.is_group && x.protocol == c.protocol && app.in_scope(&x.scope, &c.parent)).cloned().collect();
        submenu(ui, Glyph::Wrench, t("Einstellungen", "Settings"), true, |ui| {
            ui.set_min_width(180.0);
            if profiles.is_empty() {
                ui.label(egui::RichText::new(t("Keine Gruppeneinstellungen", "No group settings")).weak());
            }
            for p in &profiles {
                if ui.button(app.scoped_label(&p.name, &p.scope)).clicked() {
                    let mut tmp = c.clone();
                    tmp.setting = Some(p.id.clone());
                    app.launch(tmp, None, Some(p.name.clone()), false);
                    ui.close();
                }
            }
        });
        submenu(ui, Glyph::Key, t("Anmeldedaten", "Credentials"), true, |ui| {
            ui.set_min_width(180.0);
            if creds.is_empty() {
                ui.label(egui::RichText::new(t("Keine Gruppenanmeldedaten", "No group credentials")).weak());
            }
            for cr in &creds {
                if ui.button(app.scoped_label(&cr.name, &cr.scope)).clicked() {
                    app.launch(c.clone(), Some(cr.clone()), Some(cr.name.clone()), true);
                    ui.close();
                }
            }
            ui.separator();
            if ui.button(t("Andere Anmeldedaten...", "Other credentials...")).clicked() {
                crate::dialogs::credentials::open_connect_as(app, id);
                ui.close();
            }
        });
    });
    if mi_enabled(ui, Glyph::Disconnect, t("Trennen", "Disconnect"), connected) {
        app.disconnect(id);
    }
    if connected && mi(ui, Glyph::Refresh, t("Neu verbinden", "Reconnect")) {
        app.reconnect(id);
    }
    #[cfg(windows)]
    if c.protocol == Protocol::Putty {
        let ssh = matches!(app.effective_settings(&c), ProtoSettings::Putty(p) if p.proto == PuttyProto::Ssh);
        if ssh && mi(ui, Glyph::Transfer, t("Dateien öffnen", "Open files")) {
            app.open_files(id);
        }
    }
    if crate::dialogs::otp_view::secret_of(app, id).is_some() && mi(ui, Glyph::Key, t("OTP anzeigen", "Show OTP")) {
        crate::dialogs::otp_view::open(app, id);
    }
    ui.separator();
    let can_edit = !connected || app.cfg_bool("AllowEditOpenConn");
    if mi_enabled(ui, Glyph::Edit, t("Bearbeiten", "Edit"), can_edit) {
        crate::dialogs::conn_edit::open_edit(app, id);
    }
    if mi(ui, Glyph::Copy, t("Kopieren", "Copy")) {
        app.clipboard_conn = Some(id.to_string());
    }
    if mi_enabled(ui, Glyph::Add, t("Duplizieren", "Duplicate"), edit) {
        duplicate(app, id);
    }
    if mi_enabled(ui, Glyph::Delete, t("Löschen", "Delete"), edit) {
        confirm_delete(app, Node::Conn(id.to_string()));
    }
    ui.separator();
    // Persönlich: jede Rolle, auch im Favoritenabschnitt selbst
    let fav = app.is_favorite(id);
    let fav_text = if fav { t("Aus Favoriten entfernen", "Remove from favorites") } else { t("Zu Favoriten hinzufügen", "Add to favorites") };
    if mi_why(ui, Glyph::Star, fav_text, "", app.favorite_refusal().as_deref()) {
        app.set_favorite(id, !fav);
    }
    if c.protocol == Protocol::Rdp {
        submenu(ui, Glyph::Monitor, t("Sitzung", "Session"), true, |ui| conn_session_menu(app, ui, &c));
    }
    submenu(ui, Glyph::AppWindow, t("Anwendungen", "Applications"), true, |ui| {
        ui.set_min_width(150.0);
        // Leser bekommen keine Anwendung angeboten, die das Kennwort bräuchte (Leser-Sperre)
        let reveal = app.may_reveal_in(&c.parent);
        let apps: Vec<ExtApp> = app.apps.iter().filter(|a| a.show_in_context && (reveal || !crate::extapps::uses_password(a))).cloned().collect();
        submenu(ui, Glyph::Monitor, "Remote", true, |ui| {
            ui.set_min_width(140.0);
            if apps.is_empty() {
                ui.label(egui::RichText::new("-").weak());
            }
            for a in &apps {
                if ui.button(&a.name).clicked() {
                    run_app_for(app, a, &c, true);
                    ui.close();
                }
            }
        });
        for a in &apps {
            if ui.button(&a.name).clicked() {
                run_app_for(app, a, &c, false);
                ui.close();
            }
        }
        let seqs: Vec<KeySequence> = app.keyseqs.iter().filter(|k| k.protocol.map(|p| p == c.protocol).unwrap_or(true)).cloned().collect();
        if !seqs.is_empty() && app.sessions.for_connection(id).first().is_some_and(|s| takes_keyseq(app, *s)) {
            ui.separator();
            for k in seqs {
                if ui.button(format!("⌨ {}", k.name)).clicked() {
                    send_keyseq(app, id, &k);
                    ui.close();
                }
            }
        }
    });
    submenu(ui, Glyph::Clear, t("Weiteres", "More"), true, |ui| conn_more_menu(app, ui, &c, edit));
}

/// Untermenü "Sitzung" einer RDP-Verbindung.
fn conn_session_menu(app: &mut App, ui: &mut Ui, c: &Connection) {
    let id = c.id.as_str();
    ui.set_min_width(200.0);
    // Auf dem Server dieser Verbindung
    if mi(ui, Glyph::Users, t("Sitzungen anzeigen", "Show sessions")) {
        let host = crate::target::host_of(&c.target);
        app.open_tab(Box::new(crate::tabs::wts::WtsTab::new(&host)));
    }
    if mi(ui, Glyph::User, t("Abmelden", "Log off")) {
        let warn = app.cfg_bool("WarnLogoff");
        let idc = id.to_string();
        let do_logoff = move |app: &mut App| app.logoff_conn(&idc);
        if warn {
            app.ask(t("Abmelden", "Log off"), t("Benutzer auf dem Server wirklich abmelden?", "Really log the user off the server?"), Box::new(do_logoff));
        } else {
            do_logoff(app);
        }
    }
    ui.separator();
    if mi_why(ui, Glyph::Monitor, t("Meine Anzeige für diese Verbindung...", "My display for this connection..."), "", app.favorite_refusal().as_deref()) {
        crate::dialogs::rdp_exception::open(app, id);
    }
    // Versucht es im Takt von ReconnectTime, bis die Verbindung einmal steht (Neustart eines Servers)
    let auto = app.reconnect_ids.iter().any(|r| same_id(r, id));
    if check_item(ui, auto, Glyph::Check, t("Verbinden, sobald erreichbar", "Connect once reachable")) {
        app.toggle_reconnect(id, !auto);
        ui.close();
    }
}

/// Untermenü "Weiteres" einer Verbindung.
fn conn_more_menu(app: &mut App, ui: &mut Ui, c: &Connection, edit: bool) {
    let id = c.id.as_str();
    ui.set_min_width(190.0);
    if mi(ui, Glyph::Terminal, "Ping") {
        let host = crate::target::host_of(&c.target);
        let args = if app.cfg_bool("PingIpv4") { format!("{host} -t -4") } else { format!("{host} -t") };
        let _ = crate::winutil::shell_execute(&crate::winutil::system_file("ping.exe").display().to_string(), &args, "", false, true);
    }
    if mi(ui, Glyph::Wol, "WakeOnLAN") {
        match crate::winutil::wake_on_lan(&c.mac) {
            Ok(()) => app.log("Info", &format!("WakeOnLAN -> {} ({})", c.name, c.mac), "Remoteject.WakeOnLan"),
            Err(e) => app.error("WakeOnLAN", &format!("{e}\n{}", t("MAC-Adresse unter Bearbeiten > Zusatzdaten eintragen.", "Enter the MAC address under Edit > Additional data."))),
        }
    }
    ui.separator();
    #[cfg(windows)]
    if mi(ui, Glyph::AppWindow, t("Desktopverknüpfung", "Desktop shortcut")) {
        let title = t("Desktopverknüpfung", "Desktop shortcut");
        match crate::shortcut::on_desktop(&c.name, &c.id) {
            Ok(p) => {
                app.log("Info", &format!("{title} -> {}", p.display()), "Shortcut");
                let file = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                app.info(title, &crate::i18n::tf("\"{}\" liegt jetzt auf dem Desktop.", "\"{}\" is now on the desktop.", &[&file]));
            }
            Err(e) => app.error(title, &e),
        }
    }
    let jl = c.jumplist;
    if mi_enabled(ui, Glyph::AppWindow, if jl { t("Jumplist entfernen", "Remove from jump list") } else { t("Jumplist anzeigen", "Show in jump list") }, edit) {
        let id = c.id.clone();
        app.save_later(
            &c.name,
            move |app| {
                let mut c = app.conn(&id).cloned().ok_or_else(crate::dbfile::merge::gone_text)?;
                if !app.can_edit_in(&c.parent) {
                    return Err(crate::dbfile::rings::read_only().into());
                }
                c.jumplist = !jl;
                app.save_conn(c);
                Ok(())
            },
            |app, r| {
                app.saved_ok(r);
                crate::jumplist::update(app);
            },
        );
    }
    submenu(ui, Glyph::ArrowUp, t("Sortieren", "Sort"), true, |ui| {
        ui.set_min_width(200.0);
        let node = Node::Conn(id.to_string());
        if mi_why(ui, Glyph::ArrowUp, t("Nach oben (Strg + Hoch)", "Move up (Ctrl + Up)"), "", order_refusal(app, &node, true).as_deref()) {
            move_in_order(app, &node, true);
        }
        if mi_why(ui, Glyph::ArrowDown, t("Nach unten (Strg + Runter)", "Move down (Ctrl + Down)"), "", order_refusal(app, &node, false).as_deref()) {
            move_in_order(app, &node, false);
        }
    });
    if mi(ui, Glyph::Key, t("VerbindungsID", "Connection ID")) {
        ui.ctx().copy_text(c.id.clone());
        app.info(t("VerbindungsID", "Connection ID"), &format!("{}\n\n{}", c.id, t("Die ID wurde in die Zwischenablage kopiert.", "The ID was copied to the clipboard.")));
    }
    crate::plugins::conn_menu(app, ui, c);
}

impl App {
    pub fn selected_conn_id(&self) -> String {
        match &self.selected {
            Some(Node::Conn(id)) => id.clone(),
            _ => String::new(),
        }
    }
}

/// Externe Anwendung für eine Verbindung starten. `remote` = im Tab integriert (Anwendungen > Remote).
fn run_app_for(app: &mut App, a: &ExtApp, c: &Connection, remote: bool) {
    let spec = app.build_spec(c, None);
    if remote || a.integrate {
        let mut s = spec.clone();
        s.settings = ProtoSettings::ExtApp(crate::extapps::as_settings(a));
        s.name = format!("{} - {}", a.name, c.name);
        if let ProtoSettings::ExtApp(e) = &mut s.settings {
            e.integrate = true;
        }
        s.protocol = Protocol::ExtApp;
        s.conn_id = format!("APP-{}", new_id());
        match app.sessions.start(s, false) {
            Ok(id) => {
                if let Some(x) = app.sessions.get_mut(id) {
                    x.title = format!("{} - {}", a.name, c.name);
                }
                app.tabs.push(Tab::Session { id });
                app.active_tab = app.tabs.len() - 1;
            }
            Err(e) => app.error(&a.name, &e),
        }
    } else if let Err(e) = crate::extapps::run(a, &spec, false) {
        app.error(&a.name, &e);
    }
}

pub fn send_keyseq(app: &mut App, conn_id: &str, k: &KeySequence) {
    let Some(sid) = app.sessions.for_connection(conn_id).first().copied() else { return };
    if let Some(i) = app.tabs.iter().position(|t| matches!(t, Tab::Session { id } if *id == sid)) {
        app.active_tab = i;
    }
    send_keyseq_session(app, sid, k);
}

/// Ausgewählter Eintrag des Baums, den es noch gibt und der nicht gelöscht ist.
fn selected_node(app: &App) -> Option<Node> {
    match &app.selected {
        Some(Node::Conn(id)) => app.conn(id).filter(|c| !c.deleted).map(|_| Node::Conn(id.clone())),
        Some(Node::Folder(id)) => app.folder(id).filter(|f| !f.deleted).map(|_| Node::Folder(id.clone())),
        None => None,
    }
}

/// Ausgewählte Verbindung (Kopieren, Duplizieren).
fn selected_conn(app: &App) -> Option<String> {
    match selected_node(app) {
        Some(Node::Conn(id)) => Some(id),
        _ => None,
    }
}

/// Ordner für Neues und Eingefügtes: der ausgewählte, bei einer Verbindung deren Ordner, ohne
/// Auswahl der Wurzelordner.
pub(crate) fn selected_folder(app: &App) -> String {
    match selected_node(app) {
        Some(Node::Folder(id)) => id,
        Some(Node::Conn(id)) => app.conn(&id).map(|c| c.parent.clone()).filter(|p| app.folder(p).is_some()).unwrap_or_else(|| ROOT_FOLDER.into()),
        None => ROOT_FOLDER.into(),
    }
}

/// Gibt es eine kopierte Verbindung zum Einfügen?
fn can_paste(app: &App) -> bool {
    app.clipboard_conn.as_deref().and_then(|id| app.conn(id)).is_some_and(|c| !c.deleted)
}

/// Kopierte Verbindung in `folder` einfügen und den Bearbeiten-Dialog der Kopie öffnen.
pub(crate) fn paste_into(app: &mut App, folder: &str) {
    if !may_touch(app, folder) || !can_paste(app) {
        return;
    }
    if !app.can_edit_in(folder) {
        return app.error(t("Einfügen", "Paste"), &crate::dbfile::rings::read_only());
    }
    if let Some(src) = app.clipboard_conn.clone() {
        let team_to_area = app.in_personal(folder) && app.conn(&src).is_some_and(|c| !app.in_personal(&c.parent));
        // Aus dem Bereich ins Team: eigene Zugangsdaten gehen als Kopie mit, samt Kennwort
        let area_creds_to_team = !app.in_personal(folder)
            && app.conn(&src).is_some_and(|c| app.in_personal(&c.parent) && c.credential.as_deref().and_then(|id| app.cred(id)).is_some_and(|cr| !cr.is_group));
        copy_connection(app, &src, folder, move |app, nid| {
            crate::dialogs::conn_edit::open_edit(app, nid);
            // Nach dem Dialog, damit der Hinweis obenauf liegt
            if team_to_area {
                app.info(t("Kopieren", "Copy"), team_copy_note());
            } else if area_creds_to_team {
                app.info(t("Kopieren", "Copy"), area_copy_note());
            }
        });
    }
}

/// Kopie einer Verbindung im selben Ordner, danach ihr Bearbeiten-Dialog.
fn duplicate(app: &mut App, id: &str) {
    if !node_place(app, &Node::Conn(id.to_string())).is_some_and(|p| may_touch(app, &p)) {
        return;
    }
    if !node_editable(app, &Node::Conn(id.to_string())) {
        return app.error(t("Duplizieren", "Duplicate"), &crate::dbfile::rings::read_only());
    }
    let Some(parent) = app.conn(id).map(|c| c.parent.clone()) else { return };
    copy_connection(app, id, &parent, |app, nid| crate::dialogs::conn_edit::open_edit(app, nid));
}

/// Eintrag im Baum umbenennen (Eingabefeld an Ort und Stelle). Ist der Baum eingeklappt
/// (automatisch ausblenden), klappt er dafür auf.
fn start_rename(app: &mut App, n: Node) {
    match rename_refusal(app, &n) {
        None => {}
        Some(why) if why.is_empty() => return,
        Some(why) => return app.error(t("Umbenennen", "Rename"), &why),
    }
    let name = match &n {
        Node::Conn(id) => app.conn(id).map(|c| c.name.clone()),
        Node::Folder(id) => app.folder(id).map(|f| f.title().to_string()),
    };
    if let Some(name) = name {
        // Zugeklappte Ordner darüber öffnen, sonst stünde das Eingabefeld nirgends
        if !app.selected_fav {
            let parent = match &n {
                Node::Conn(id) => app.conn(id).map(|c| c.parent.clone()),
                Node::Folder(id) => app.folder(id).map(|f| f.parent.clone()),
            };
            let above: Vec<String> = parent.map(|p| app.ancestors(&p).iter().map(|f| f.id.clone()).collect()).unwrap_or_default();
            for id in above {
                if let Some(f) = app.folder_mut(&id) {
                    f.expanded = true;
                }
            }
        }
        app.rename = Some((n, name));
        app.tree_peek = true;
    }
}

/// Warum sich der Eintrag nicht umbenennen lässt, `None`: es geht. Leer: ohnehin nichts zu
/// ändern (nur ausgegraut); der persönliche Bereich selbst behält seinen Namen.
fn rename_refusal(app: &App, n: &Node) -> Option<String> {
    if matches!(n, Node::Folder(id) if app.is_personal_root(id)) {
        return Some(crate::dbfile::personal::area_fixed());
    }
    if !node_place(app, n).is_some_and(|p| may_touch(app, &p)) {
        return Some(String::new());
    }
    (!node_editable(app, n)).then(crate::dbfile::rings::read_only)
}

/// Kopie einer Verbindung nach `target`. Aus dem Team in den persönlichen Bereich ohne
/// Zugangsdaten und Einstellungen der Quelle (dort wären sie für den Besitzer lesbar, auch für
/// einen Leser); sonst mit Kopien ihrer eigenen Einträge, aus dem Bereich ins Team also samt
/// Kennwort (Hinweis `area_copy_note` in `paste_into`).
/// `then` läuft danach mit der Kennung der Kopie.
fn copy_connection(app: &mut App, id: &str, target: &str, then: impl FnOnce(&mut App, &str) + 'static) {
    let (src, to) = (id.to_string(), target.to_string());
    app.save_later(
        &app.node_name(&Node::Conn(src.clone())),
        move |app| copy_in(app, &src, &to),
        move |app, r| {
            if let Some((id, dropped)) = app.saved_ok(r) {
                app.selected = Some(Node::Conn(id.clone()));
                dropped_note(app, &dropped);
                then(app, &id);
            }
        },
    );
}

/// Die Kopie anlegen, in einem Vorgang: ihre Kennung und die Namen der Zuordnungen, die am Ziel nicht
/// gelten.
fn copy_in(app: &mut App, id: &str, target: &str) -> Result<(String, Vec<String>), crate::fault::Fault> {
    let c = app.conn(id).cloned().ok_or_else(crate::dbfile::merge::gone_text)?;
    if app.folder(target).is_none_or(|f| f.deleted) {
        return Err(t("Der Zielordner liegt im Papierkorb.", "The target folder is in the recycle bin.").into());
    }
    if !app.can_edit_in(target) {
        return Err(crate::dbfile::rings::read_only().into());
    }
    let mut n = c.clone();
    n.id = new_id();
    n.name = format!("{} ({})", c.name, t("Kopie", "Copy"));
    n.last_connection = None;
    n.con_time = 0;
    n.last_con_time = 0;
    n.parent = target.to_string();
    n.deleted = false;
    // eigene Einstellungen und Anmeldedaten mitkopieren, im Bereich des Ziels; Gruppen nur
    // verweisen, und nur, wenn sie dort im Bereich liegen
    let mut dropped = Vec::new();
    let (mut new_set, mut new_cred) = (None, None);
    let team_to_area = app.in_personal(target) && !app.in_personal(&c.parent);
    if team_to_area {
        n.credential = None;
        n.setting = None;
    }
    if let Some(p) = n.setting.as_deref().and_then(|s| app.profile(s)).cloned() {
        if !p.is_group {
            let mut np = p.clone();
            np.id = new_id();
            np.name = np.id.to_lowercase();
            np.scope = target.to_string();
            n.setting = Some(np.id.clone());
            new_set = Some(np);
        } else if !app.in_scope(&p.scope, target) {
            n.setting = None;
            dropped.push(p.name.clone());
        }
    }
    if let Some(cr) = n.credential.as_deref().and_then(|s| app.cred(s)).cloned() {
        if !cr.is_group {
            let mut nc = cr.clone();
            nc.id = new_id();
            nc.name = nc.id.to_lowercase();
            nc.scope = target.to_string();
            n.credential = Some(nc.id.clone());
            new_cred = Some(nc);
        } else if !app.in_scope(&cr.scope, target) {
            n.credential = None;
            dropped.push(cr.name.clone());
        }
    }
    let nid = n.id.clone();
    if let Some(p) = new_set {
        app.save_profile(p);
    }
    if let Some(c) = new_cred {
        app.save_cred(c);
    }
    app.save_conn(n);
    Ok((nid, dropped))
}

/// Hinweis beim Kopieren aus dem Team in den persönlichen Bereich.
pub(crate) fn team_copy_note() -> &'static str {
    t(
        "Die Kopie im persönlichen Bereich kommt ohne Anmeldedaten und Einstellungen aus dem Team, auch geerbte gelten dort nicht. Bitte bei Bedarf eigene hinterlegen.",
        "The copy in the personal area comes without credentials and settings from the team, inherited ones do not apply there either. Please add your own if needed.",
    )
}

/// Hinweis beim Kopieren aus dem persönlichen Bereich ins Team, wenn eigene Zugangsdaten mitgehen.
pub(crate) fn area_copy_note() -> &'static str {
    t(
        "Die Anmeldedaten der Kopie liegen jetzt im Team und sind für alle mit Recht auf diesen Ordner lesbar.",
        "The credentials of the copy are now in the team and readable by everyone with access to this folder.",
    )
}

fn folder_menu(app: &mut App, ui: &mut Ui, id: String) {
    ui.set_min_width(190.0);
    let is_root = same_id(&id, ROOT_FOLDER);
    let deleted = app.folder(&id).map(|f| f.deleted).unwrap_or(false);
    // Ohne Recht (auch nur lesend in diesem Ordner) ist alles Schreibende aus, "Bearbeiten"
    // zeigt nur an
    let edit = app.can_edit_in(&id);
    if app.restore_mode && deleted {
        if mi_enabled(ui, Glyph::Refresh, t("Wiederherstellen", "Restore"), edit) {
            restore_node(app, &Node::Folder(id.clone()));
        }
        return;
    }
    ui.add_enabled_ui(edit, |ui| {
        submenu(ui, Glyph::New, t("Neu", "New"), true, |ui| {
            ui.set_min_width(190.0);
            if mi(ui, Glyph::Folder, t("Ordner", "Folder")) {
                crate::dialogs::folder_edit::open_new(app, &id);
            }
            submenu(ui, Glyph::Monitor, t("Verbindung", "Connection"), true, |ui| {
                ui.set_min_width(190.0);
                for p in Protocol::ALL {
                    if mi(ui, crate::icons::system_glyph(crate::icons::icon_for_protocol(p)).unwrap_or(Glyph::Monitor), tk(p.label_key())) {
                        crate::dialogs::conn_edit::open_new(app, &id, Some(p));
                    }
                }
            });
        });
    });
    if mi(ui, Glyph::Edit, t("Bearbeiten", "Edit")) {
        crate::dialogs::folder_edit::open_edit(app, &id);
    }
    // Nur Administratoren, nur Ebene 1 bis 3
    if crate::dialogs::access::may_open(app, &id) && mi(ui, Glyph::Lock, t("Rechte am Ordner…", "Folder permissions…")) {
        crate::dialogs::access::open(app, &id);
    }
    let (_, cs) = app.children(&id);
    let conn_ids: Vec<String> = cs.iter().map(|c| c.id.clone()).collect();
    if mi_enabled(ui, Glyph::Connect, t("Alle verbinden", "Connect all"), !conn_ids.is_empty()) {
        for c in &conn_ids {
            app.connect(c, None);
        }
    }
    if mi_enabled(ui, Glyph::Copy, t("Einfügen", "Paste"), edit && can_paste(app)) {
        paste_into(app, &id);
    }
    if !is_root {
        let no_delete = delete_refusal(app, &Node::Folder(id.clone()));
        if mi_why(ui, Glyph::Delete, t("Löschen", "Delete"), "", no_delete.as_deref()) {
            confirm_delete(app, Node::Folder(id.clone()));
        }
        submenu(ui, Glyph::ArrowUp, t("Sortieren", "Sort"), true, |ui| {
            ui.set_min_width(200.0);
            let node = Node::Folder(id.clone());
            if mi_why(ui, Glyph::ArrowUp, t("Nach oben (Strg + Hoch)", "Move up (Ctrl + Up)"), "", order_refusal(app, &node, true).as_deref()) {
                move_in_order(app, &node, true);
            }
            if mi_why(ui, Glyph::ArrowDown, t("Nach unten (Strg + Runter)", "Move down (Ctrl + Down)"), "", order_refusal(app, &node, false).as_deref()) {
                move_in_order(app, &node, false);
            }
        });
    } else {
        let on = app.tree_checkboxes;
        if check_item(ui, on, Glyph::Check, t("Checkboxen", "Check boxes")) {
            app.tree_checkboxes = !on;
            ui.close();
        }
        if app.tree_checkboxes {
            // Ordner und inzwischen Gelöschtes zählen nicht mit
            let ids: Vec<String> = app.checked.iter().filter(|id| app.conn(id).is_some_and(|c| !c.deleted)).cloned().collect();
            let n = ids.len();
            if mi_enabled(ui, Glyph::Connect, &crate::i18n::tf("Markierte verbinden ({})", "Connect checked ({})", &[&n.to_string()]), n > 0) {
                for c in ids {
                    app.connect(&c, None);
                }
            }
        }
    }
    crate::plugins::folder_menu(app, ui, &id);
}

/// Gelöschten Eintrag zurückholen, Eltern mit; bei Ordnern auch die Kinder.
fn restore_node(app: &mut App, n: &Node) {
    let n = n.clone();
    app.save_later(
        &app.node_name(&n),
        move |app| {
            if node_place(app, &n).is_none() {
                return Err(crate::dbfile::merge::gone_text().into());
            }
            if !node_editable(app, &n) {
                return Err(crate::dbfile::rings::read_only().into());
            }
            restore_rec(app, &n);
            Ok(())
        },
        |app, r| {
            if app.saved_ok(r).is_some() {
                app.log("Info", t("Eintrag wiederhergestellt", "Entry restored"), "Remoteject.Restore");
            }
        },
    );
}

fn restore_rec(app: &mut App, n: &Node) {
    if !node_editable(app, n) {
        return;
    }
    let parent = match n {
        Node::Conn(id) => app.conn(id).map(|c| c.parent.clone()),
        Node::Folder(id) => app.folder(id).map(|f| f.parent.clone()),
    };
    if let Some(p) = parent {
        let chain: Vec<Folder> = app.ancestors(&p).into_iter().filter(|f| f.deleted).cloned().collect();
        for mut f in chain {
            f.deleted = false;
            app.save_folder(f);
        }
    }
    match n {
        Node::Conn(id) => {
            if let Some(mut c) = app.conn(id).cloned() {
                c.deleted = false;
                app.save_conn(c);
            }
        }
        Node::Folder(id) => {
            let kids_c: Vec<Connection> = app.conns.iter().filter(|c| same_id(&c.parent, id)).cloned().collect();
            let kids_f: Vec<String> = app.folders.iter().filter(|f| same_id(&f.parent, id)).map(|f| f.id.clone()).collect();
            if let Some(mut f) = app.folder(id).cloned() {
                f.deleted = false;
                app.save_folder(f);
            }
            for mut c in kids_c {
                c.deleted = false;
                app.save_conn(c);
            }
            for f in kids_f {
                restore_rec(app, &Node::Folder(f));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Dokumentbereich mit Tabs

/// Schlüssel im Reiter: eine Web-Sitzung mit Formular-Anmeldung (automatisch beim Laden) und
/// Anmeldedaten, die das Konto einfüllen darf (Leser-Sperre wie bei "BN & KW setzen").
fn relogin_ready(app: &App, id: u64) -> bool {
    let Some(s) = app.sessions.get(id) else { return false };
    let sp = &s.spec;
    #[cfg(windows)]
    let has_view = s.web.is_some();
    #[cfg(not(windows))]
    let has_view = false;
    let e = &sp.cred_extra;
    has_view && sp.protocol == Protocol::Web && sp.may_reveal && sp.has_cred && e.web_auth_mode != 1 && (!sp.username.is_empty() || !sp.password.is_empty() || crate::otp::current_code(&e.otp_secret).is_some())
}

/// Anmeldedaten der Sitzung noch einmal in die Seite füllen; mit "Automatisch bestätigen" wird
/// auch abgeschickt (bzw. der Anmeldeknopf geklickt).
fn relogin(app: &mut App, id: u64) {
    if !relogin_ready(app, id) {
        return;
    }
    app.relogin_count += 1;
    #[cfg(windows)]
    if let Some(s) = app.sessions.get(id) {
        if let Some(w) = s.web.as_ref() {
            w.fill_login(&s.spec);
        }
    }
}

/// Erster Tab, den die Leiste zeichnet (Breiten `widths`, dazwischen je 10 Punkte, Platz `room`):
/// so wenig verschoben wie möglich, damit der aktive ganz zu sehen ist. Passen alle Tabs ab einem
/// weiter links, rückt die Leiste dorthin zurück (etwa nach dem Schließen).
fn first_tab(widths: &[f32], active: usize, first: usize, room: f32) -> usize {
    let Some(last) = widths.len().checked_sub(1) else { return 0 };
    let active = active.min(last);
    let fits = |from: usize, to: usize| widths[from..=to].iter().sum::<f32>() + 10.0 * (to - from) as f32 <= room;
    let mut first = first.min(active);
    while first < active && !fits(first, active) {
        first += 1;
    }
    while first > 0 && fits(first - 1, last) {
        first -= 1;
    }
    first
}

fn documents(app: &mut App, ui: &mut Ui) {
    let pal = app.pal;
    if app.tabs.is_empty() {
        app.tab_rect = None;
        if app.no_db() {
            start_screen(app, ui);
        }
        return;
    }
    if app.active_tab >= app.tabs.len() {
        app.active_tab = app.tabs.len() - 1;
    }
    // Tab-Leiste
    // Mit einem Theme flache Reiter ohne Schräge und Lücke, der gewählte mit Strich in der Akzentfarbe
    let flat = pal.tokens();
    let strip_h = if flat.is_some() { 27.0 } else { 21.0 };
    let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), strip_h), Sense::hover());
    ui.painter().add(bar(strip, pal.strip, &pal));
    if flat.is_none() {
        ui.painter().line_segment([strip.left_bottom() + vec2(0.0, -0.5), strip.right_bottom() + vec2(0.0, -0.5)], Stroke::new(1.0, pal.border));
    }
    let mut x = strip.left() + if flat.is_some() { 0.0 } else { 4.0 };
    let mut close_idx = None;
    let mut activate = None;
    let titles: Vec<(String, TabIcon, bool, bool)> = app
        .tabs
        .iter()
        .map(|t| match t {
            Tab::Session { id } => {
                let s = app.sessions.get(*id);
                let title = s.map(|s| s.title.clone()).unwrap_or_default();
                let icon = s.map(|s| TabIcon::Id(session_icon(app, &s.spec))).unwrap_or(TabIcon::Glyph(Glyph::Monitor));
                let waiting = s.map(|s| s.state == SessState::Starting).unwrap_or(false);
                (title, icon, waiting, relogin_ready(app, *id))
            }
            Tab::View(v) => (v.title(), TabIcon::Glyph(v.glyph()), false, false),
        })
        .collect();
    let mut relogin_idx = None;
    let active_i = app.active_tab;
    let font_of = move |i: usize| if i == active_i { crate::theme::bold(12.0) } else { FontId::proportional(12.0) };
    // Volle Breite je Tab: Platz für das Schließen-X am rechten Rand, davor der Schlüssel
    let widths: Vec<f32> = titles
        .iter()
        .enumerate()
        .map(|(i, (title, _, _, key))| ui.painter().layout_no_wrap(title.clone(), font_of(i), pal.text).size().x + 50.0 + if *key { 18.0 } else { 0.0 })
        .collect();
    // Feste Kante vor dem Pfeil: ein Tab steht ganz davor oder gar nicht, der Rest steht in der
    // Liste hinter dem Pfeil
    let limit = strip.right() - 22.0;
    app.tab_first = first_tab(&widths, app.active_tab, app.tab_first, limit - x);
    // Ziehen: gezogener Tab und die Flächen aller gezeichneten Tabs
    let mut dragged: Option<usize> = None;
    let mut rects: Vec<(usize, Rect)> = Vec::with_capacity(titles.len());
    for (i, (title, icon, waiting, key)) in titles.iter().enumerate().skip(app.tab_first) {
        let active = i == app.active_tab;
        let font = font_of(i);
        let w = widths[i];
        let r = match flat {
            Some(_) => Rect::from_min_size(pos2(x, strip.top()), vec2(w + 10.0, strip_h)),
            None => Rect::from_min_size(pos2(x, strip.top() + 2.0), vec2(w, strip_h - 2.0)),
        };
        // Der erste steht immer da, auch wenn er allein breiter ist als die Leiste
        if r.right() > limit && i != app.tab_first {
            break;
        }
        if let Some(t) = flat {
            let hover = ui.rect_contains_pointer(r);
            if active || hover {
                ui.painter().rect_filled(r, 0.0, if active { t.chrome } else { t.control_hover });
            }
            ui.painter().vline(r.right() - 0.5, r.y_range(), Stroke::new(1.0, t.split));
            if active {
                frameject::look::mark(ui.painter(), r, t);
            }
        } else {
            // schräge linke Kante
            let pts = vec![pos2(r.left() - 8.0, r.bottom()), pos2(r.left() + 4.0, r.top()), pos2(r.right(), r.top()), pos2(r.right(), r.bottom())];
            ui.painter().add(egui::Shape::convex_polygon(pts.clone(), if active { pal.tab_active } else { pal.tab_inactive }, Stroke::new(1.0, pal.border)));
            if active {
                ui.painter().line_segment([pos2(r.left() - 7.0, r.bottom()), pos2(r.right() - 1.0, r.bottom())], Stroke::new(2.0, pal.tab_active));
            }
        }
        let pad = if flat.is_some() { 5.0 } else { 0.0 };
        let icon_r = Rect::from_min_size(pos2(r.left() + 4.0 + pad, (r.center().y - 8.0).round()), vec2(15.0, 15.0));
        match icon {
            TabIcon::Glyph(g) => icons::paint(ui.painter(), icon_r, *g, pal.dark),
            TabIcon::Id(id) => icons::paint_icon_id(ui, icon_r, id, &app.icon_tex, pal.dark),
        }
        let col = if *waiting { pal.text_weak } else { pal.text };
        ui.painter().text(pos2(r.left() + 22.0 + pad, r.center().y), Align2::LEFT_CENTER, title, font, col);
        // Feste Kennung je Tab statt der Stelle: sonst risse das Ziehen nach dem ersten Platztausch ab
        let tab_id = match &app.tabs[i] {
            Tab::Session { id } => ui.scope_id().with(("tab_s", *id)),
            Tab::View(v) => ui.scope_id().with(("tab_v", v.title())),
        };
        let resp = ui.interact(r, tab_id, Sense::click_and_drag());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title.as_str()));
        rects.push((i, r));
        if resp.clicked() || resp.drag_started() {
            activate = Some(i);
        }
        if resp.dragged() {
            dragged = Some(i);
        }
        // Schließen-X: nach dem Tab angelegt, liegt also oben und bekommt den Klick
        let x_r = Rect::from_center_size(pos2(r.right() - 10.0, r.center().y), vec2(14.0, 14.0));
        let x_resp = ui.interact(x_r, ui.id().with(("tab_x", i)), Sense::click()).on_hover_text(t("Schließen", "Close"));
        ui_util::name_button(&x_resp, &crate::i18n::tf("Tab {} schließen", "Close tab {}", &[title]));
        if x_resp.hovered() {
            ui.painter().rect_filled(x_r, 2.0, pal.border);
        }
        icons::paint(ui.painter(), x_r.shrink(2.0), Glyph::Close, pal.dark);
        if x_resp.clicked() {
            close_idx = Some(i);
        }
        // Schlüssel: Anmeldedaten noch einmal schicken (wie "BN & KW setzen")
        if *key {
            let k_r = Rect::from_center_size(pos2(r.right() - 28.0, r.center().y), vec2(14.0, 14.0));
            let label = t("Anmeldedaten erneut senden", "Send sign-in data again");
            let k_resp = ui.interact(k_r, ui.scope_id().with(("tab_key", i)), Sense::click()).on_hover_text(label);
            k_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
            if k_resp.hovered() {
                ui.painter().rect_filled(k_r, 2.0, pal.border);
            }
            icons::paint(ui.painter(), k_r.shrink(1.0), Glyph::Key, pal.dark);
            if k_resp.clicked() {
                relogin_idx = Some(i);
            }
        }
        if resp.middle_clicked() {
            close_idx = Some(i);
        }
        resp.context_menu(|ui| {
            ui.set_min_width(170.0);
            // Sitzungen bringen ihr eigenes "Schließen" am Ende des Menüs mit
            if let Tab::Session { id } = &app.tabs[i] {
                session_tab_menu(app, ui, *id);
            } else if ui.button(t("Schließen", "Close")).clicked() {
                close_idx = Some(i);
                ui.close();
            }
        });
        x += w + 10.0;
    }
    // Gezogener Tab wandert an die Stelle des Tabs unter dem Mauszeiger
    if let (Some(from), Some(p)) = (dragged, ui.ctx().pointer_interact_pos()) {
        // Erst tauschen, wenn der gezogene Tab danach unter dem Mauszeiger liegt: ein schmaler spränge
        // über einem breiten sonst in jedem Bild hin und her
        let w = widths[from];
        let to = rects.iter().find(|(i, r)| p.x >= r.left() - 4.0 && p.x <= r.right() + 6.0 && if *i > from { p.x >= r.right() - w } else { p.x <= r.left() + w }).map(|(i, _)| *i);
        if let Some(to) = to.filter(|to| *to != from) {
            app.move_tab(from, to);
            activate = None;
        }
    }
    // rechts: Liste aller Tabs (Schließen sitzt an jedem Tab)
    let list_r = Rect::from_center_size(pos2(strip.right() - 9.0, strip.center().y), vec2(14.0, 14.0));
    icons::paint(ui.painter(), list_r, Glyph::ChevronDown, pal.dark);
    let list_label = t("Alle Tabs", "All tabs");
    let lr = ui.interact(list_r, ui.id().with("tab_list"), Sense::click()).on_hover_text(list_label);
    lr.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, list_label));
    egui::Popup::menu(&lr).show(|ui| {
        for (i, (title, _, _, _)) in titles.iter().enumerate() {
            if ui.selectable_label(i == app.active_tab, title.as_str()).clicked() {
                activate = Some(i);
                ui.close();
            }
        }
    });
    if let Some(Tab::Session { id }) = relogin_idx.and_then(|i| app.tabs.get(i)) {
        relogin(app, *id);
    }
    if let Some(i) = activate {
        app.active_tab = i;
        if let Some(Tab::Session { id }) = app.tabs.get(i) {
            app.sessions.request_focus(*id);
            app.tree_focus = false;
        }
    }
    // Inhalt
    let content = ui.available_rect_before_wrap();
    let idx = app.active_tab;
    let is_session = matches!(app.tabs.get(idx), Some(Tab::Session { .. }));
    if is_session {
        let Some(Tab::Session { id }) = app.tabs.get(idx) else { return };
        let id = *id;
        let mut r = content.shrink2(vec2(1.0, 1.0));
        ui.painter().rect_filled(content, 0.0, if pal.dark { Color32::from_rgb(0x10, 0x10, 0x12) } else { Color32::from_rgb(0x2b, 0x2b, 0x2b) });
        // Die Adressleiste nimmt der Webseite oben Platz weg
        r.min.y += crate::webbar::height(app, id);
        app.tab_rect = Some(r);
        let detached = app.sessions.is_detached(id);
        #[cfg(windows)]
        let is_term = app.sessions.get(id).is_some_and(|s| s.term.is_some());
        #[cfg(not(windows))]
        let is_term = false;
        #[cfg(windows)]
        let is_transfer = app.sessions.get(id).is_some_and(|s| s.transfer.is_some());
        #[cfg(not(windows))]
        let is_transfer = false;
        if let Some(s) = app.sessions.get(id).filter(|_| !is_term && !is_transfer) {
            let embedded = s.embed && (s.hwnd.is_some() || s.has_view());
            if !embedded {
                let msg = if s.state == SessState::Starting {
                    format!("{}\n{}", s.spec.name, t("Verbindung wird aufgebaut ...", "Connecting ..."))
                } else {
                    format!("{}\n{}", s.spec.name, t("Die Verbindung läuft in einem eigenen Fenster.", "The connection runs in its own window."))
                };
                // gelöste RDP-Sitzung: Hinweis samt Knöpfen weiter unten, sonst nur der Text
                if !detached {
                    ui.painter().text(content.center(), Align2::CENTER_CENTER, msg, FontId::proportional(15.0), Color32::from_gray(220));
                }
            }
        }
        ui.allocate_rect(content, Sense::hover());
        #[cfg(windows)]
        if r.top() > content.top() + 1.0 {
            crate::webbar::show(app, ui, id, Rect::from_min_max(content.min, pos2(content.right(), r.top())));
        }
        #[cfg(windows)]
        if is_term {
            term_content(app, ui, id, r);
        }
        #[cfg(windows)]
        if is_transfer {
            let free = app.dialogs.is_empty() && app.new_dialogs.is_empty() && !app.locked;
            let keys = free && !app.tree_focus;
            let window = app.host_hwnd.map_or(0, |h| h as isize);
            let actions = app.sessions.transfer_mut(id).map(|x| x.show(ui, r, &pal, free, keys, window)).unwrap_or_default();
            for a in actions {
                crate::dialogs::transfer::run(app, id, a);
            }
        }
        if detached {
            let name = app.sessions.get(id).map(|s| s.spec.name.clone()).unwrap_or_default();
            let where_ = if app.sessions.is_fullscreen(id) { t("Die Verbindung läuft im Vollbild.", "The connection runs in full screen.") } else { t("Die Verbindung läuft in einem eigenen Fenster.", "The connection runs in its own window.") };
            let hint = format!("{name}\n{where_}");
            let area = Rect::from_center_size(content.center(), vec2(content.width().min(420.0), 130.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::top_down(egui::Align::Center)), |ui| {
                ui.label(egui::RichText::new(hint).size(15.0).color(Color32::from_gray(220)));
                ui.add_space(10.0);
                let (front, back) = (t("Fenster nach vorn", "Bring window to front"), t("In Tab zurückholen", "Return to tab"));
                ui.horizontal(|ui| {
                    // Knöpfe mittig: Breite gemessen, Beschriftung plus Innenabstand je Knopf
                    let font = egui::TextStyle::Button.resolve(ui.style());
                    let pad = ui.spacing().button_padding.x;
                    let text_w = |s: &str| ui.painter().layout_no_wrap(s.to_string(), font.clone(), Color32::BLACK).size().x;
                    let total = text_w(front) + text_w(back) + 4.0 * pad + ui.spacing().item_spacing.x;
                    ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
                    if ui.button(front).clicked() {
                        app.sessions.bring_to_front(id);
                    }
                    if ui.button(back).clicked() {
                        app.sessions.redock(id);
                    }
                });
            });
        }
    } else {
        app.tab_rect = None;
        let mut tab = std::mem::replace(&mut app.tabs[idx], Tab::Session { id: 0 });
        if let Tab::View(v) = &mut tab {
            let frame = egui::Frame::new().fill(pal.bg).inner_margin(egui::Margin::same(6));
            ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
                frame.show(ui, |ui| {
                    ui.set_min_size(content.size() - vec2(12.0, 12.0));
                    v.ui(ui, app);
                });
            });
        }
        if idx < app.tabs.len() {
            app.tabs[idx] = tab;
        }
    }
    if let Some(i) = close_idx {
        app.close_tab(i);
    }
}

/// Hat die Ansicht im aktiven Tab gerade einen eigenen Dialog offen (`TabView::captures_keys`) oder
/// der Dateitransfer einen Editor?
/// Dann gehören ihr die Tasten, wie dem Terminal: Strg+F und die Tasten des Baums wirken nicht.
fn view_captures_keys(app: &App) -> bool {
    #[cfg(windows)]
    if app.active_session().and_then(|id| app.sessions.get(id)).and_then(|s| s.transfer.as_ref()).is_some_and(|x| x.editor_has_keys()) {
        return true;
    }
    matches!(app.tabs.get(app.active_tab), Some(Tab::View(v)) if v.captures_keys())
}

/// Hat das Terminal im aktiven Tab die Tasten (seit dem letzten Bild)?
fn terminal_focused(app: &App) -> bool {
    #[cfg(windows)]
    {
        app.active_session().and_then(|id| app.sessions.get(id)).and_then(|s| s.term.as_ref()).is_some_and(|t| t.view.focused)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        false
    }
}

/// Inhalt eines Tabs mit eingebautem Terminal: das Terminal selbst, solange es eine Shell gibt
/// (nach dem Ende mit Fehler ihr letztes Bild mit der Meldung von ssh), darunter Meldung und
/// "Neu verbinden".
#[cfg(windows)]
fn term_content(app: &mut App, ui: &mut Ui, id: u64, r: Rect) {
    let name = app.sessions.get(id).map(|s| s.spec.name.clone()).unwrap_or_default();
    let Some(tt) = app.sessions.term_mut(id) else { return };
    let fail = tt.failure_text().map(str::to_string);
    let has_shell = tt.shell().is_some();
    let bar_h = if fail.is_some() && has_shell { 76.0_f32.min(r.height() / 2.0) } else { 0.0 };
    let term_rect = Rect::from_min_max(r.min, pos2(r.max.x, r.max.y - bar_h));
    // Je Sitzung eine eigene Kennung: Fokus und Markierung hängen daran
    ui.push_id(("terminal", id), |ui| tt.show(ui, term_rect));
    let mut reconnect = false;
    match fail {
        None if !has_shell => {
            let msg = format!("{name}\n{}", t("Verbindung wird aufgebaut ...", "Connecting ..."));
            ui.painter().text(r.center(), Align2::CENTER_CENTER, msg, FontId::proportional(15.0), Color32::from_gray(220));
        }
        None => {}
        Some(text) => {
            let area = if has_shell {
                Rect::from_min_max(pos2(r.min.x, r.max.y - bar_h), r.max)
            } else {
                Rect::from_center_size(r.center(), vec2(r.width().min(520.0), 170.0))
            };
            ui.painter().rect_filled(area, 0.0, Color32::from_rgb(0x3a, 0x2a, 0x2a));
            ui.scope_builder(egui::UiBuilder::new().max_rect(area.shrink(8.0)).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
                if !has_shell {
                    ui.label(egui::RichText::new(&name).size(15.0).color(Color32::from_gray(230)));
                }
                ui.horizontal(|ui| {
                    let button = t("Neu verbinden", "Reconnect");
                    let font = egui::TextStyle::Button.resolve(ui.style());
                    let bw = ui.painter().layout_no_wrap(button.to_string(), font, Color32::BLACK).size().x + 2.0 * ui.spacing().button_padding.x;
                    ui.add_sized(vec2((ui.available_width() - bw - 12.0).max(50.0), 0.0), egui::Label::new(egui::RichText::new(text).color(Color32::from_gray(230))).wrap());
                    reconnect = ui.button(button).clicked();
                });
            });
        }
    }
    if reconnect {
        app.sessions.term_reconnect(id);
    }
}

/// Mitte ohne geöffnete Datenbank und ohne Tabs: Anlegen, Öffnen und die zuletzt verwendeten.
fn start_screen(app: &mut App, ui: &mut Ui) {
    use crate::dialogs::database as dbs;
    let pal = app.pal;
    // Gesperrt beendet: bis zur Anmeldung an der gesperrten öffnet keine Datenbank ohne Kennwort
    let locked = app.db_reg.locked.is_some();
    let recent = app.db_reg.recent(dbs::RECENT);
    let h = 150.0 + recent.len().max(1) as f32 * 22.0 + if locked { 22.0 } else { 0.0 };
    let rect = ui.max_rect();
    ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_center_size(rect.center(), vec2(540.0, h))), |ui| {
        egui::Frame::new().fill(pal.panel).stroke(Stroke::new(1.0, pal.border)).inner_margin(egui::Margin::same(16)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                icons::paint(ui.painter(), r, Glyph::Database, pal.dark);
                ui.label(egui::RichText::new(t("Keine Datenbank geöffnet", "No database open")).size(16.0).color(pal.label_blue));
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui_util::icon_button(ui, Glyph::Database, t("Neue Datenbank", "New database"), true).clicked() {
                    dbs::new_database(app);
                }
                if ui_util::icon_button(ui, Glyph::Open, t("Datenbank öffnen", "Open database"), true).clicked() {
                    dbs::open_database(app);
                }
            });
            if locked {
                ui.add_space(6.0);
                ui.label(egui::RichText::new(t("Gesperrt beendet: bis zur Anmeldung an der gesperrten Datenbank verlangt jede Datenbank das Kennwort.", "Closed while locked: until the locked database is signed in to, every database asks for the password.")).color(pal.danger));
            }
            ui.add_space(14.0);
            ui.label(egui::RichText::new(t("Zuletzt verwendet", "Recently used")).strong());
            ui.add_space(4.0);
            if recent.is_empty() {
                ui.label(egui::RichText::new(t("Noch keine Datenbank verwendet.", "No database used yet.")).color(pal.text_weak));
            }
            for i in recent {
                let (name, path) = dbs::entry_info(app, i);
                if dbs::db_item(ui, &name, false, pal.dark).on_hover_text(path.as_str()).clicked() {
                    dbs::switch_to(app, i);
                }
            }
        });
    });
}

// ---------------------------------------------------------------------------
// Statuszeile und Auto-Hide-Leiste

fn status_bar(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        a11y_group(ui, egui::Role::Status, t("Statusleiste", "Status bar"));
        ui.spacing_mut().item_spacing.x = 6.0;
        // Server-Datenbank nur lesend: vorne, damit eine lange Meldung sie nicht verdrängt
        if let Some(r) = app.db.remote().filter(|r| !app.placeholder && r.offline()) {
            let l = ui.label(egui::RichText::new(crate::app::read_only_text()).size(11.5).color(app.pal.danger));
            // Abgelehntes Zertifikat (etwa ohne VPN ein anderer Server unter der Adresse)
            if let Some(why) = r.offline_reason() {
                l.on_hover_text(why);
            }
        }
        if let Some(s) = app.saving_text() {
            ui.label(egui::RichText::new(s).size(11.5).color(app.pal.label_blue));
        }
        // Nachricht auf Labelbreite/4 Zeichen gekürzt
        let max_chars = ((ui.available_width() - 80.0).max(0.0) / 4.0) as usize;
        let status: String = app.status.chars().take(max_chars).collect();
        for text in [t("Letzte Meldung:", "Last message:"), status.as_str()] {
            let r = ui.label(egui::RichText::new(text).size(11.5));
            let label = text.to_string();
            r.widget_info(move || egui::WidgetInfo::labeled(egui::Role::TextInput, true, &label));
            ui.ctx().accesskit_node_builder(r.id, |n| n.set_read_only());
        }
        // Direkt nach dem Löschen, bis die nächste Meldung kommt
        let fresh = app.can_open_db() && app.dialogs.is_empty() && app.undo_step().is_some_and(|s| s.status == app.status);
        if fresh && ui.link(egui::RichText::new(t("Rückgängig", "Undo")).size(11.5).color(app.pal.label_blue).underline()).on_hover_text(t("Strg+Z", "Ctrl+Z")).clicked() {
            app.undo_last_delete();
        }
    });
}

// ---------------------------------------------------------------------------
// Sperrbildschirm

/// Sperrbildschirm: nur Kennwort, bei Konten mit Schlüsseldatei auch diese (vorbelegt aus der
/// Liste). Keine andere Datenbank und kein Merken: gesperrt führt kein Weg in eine andere.
fn lock_screen(app: &mut App, ui: &mut Ui) {
    if app.login.is_some() {
        login_screen(app, ui);
        return;
    }
    let pal = app.pal;
    // Entsperren verlangt immer das Kennwort des angemeldeten Kontos
    let me = app.db.file().map(|f| (f.me().username.clone(), f.me().uses_keyfile));
    let uses_keyfile = me.as_ref().is_some_and(|(_, k)| *k);
    let rect = ui.max_rect();
    let h = if uses_keyfile { 250.0 } else { 200.0 };
    ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_center_size(rect.center(), vec2(340.0, h))), |ui| {
        egui::Frame::new().fill(pal.panel).stroke(Stroke::new(1.0, pal.border)).inner_margin(egui::Margin::same(16)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                icons::paint(ui.painter(), r, Glyph::Lock, pal.dark);
                ui.label(egui::RichText::new(t("Remoteject ist gesperrt", "Remoteject is locked")).size(16.0).color(pal.label_blue));
            });
            ui.add_space(10.0);
            let mut go = false;
            if let Some((u, _)) = &me {
                ui.label(format!("{} ({}: {u})", t("Kennwort", "Password"), t("Konto", "Account")));
                let rp = crate::ui_util::password_edit(ui, &mut app.lock_input, 300.0, true, None);
                let rk = if uses_keyfile {
                    ui.add_space(4.0);
                    ui.label(t("Schlüsseldatei", "Key file"));
                    Some(
                        ui.horizontal(|ui| {
                            let rk = ui.add(egui::TextEdit::singleline(&mut app.lock_keyfile).desired_width(300.0 - 110.0));
                            if ui.add(egui::Button::new(t("Durchsuchen...", "Browse...")).min_size(vec2(102.0, 20.0))).clicked() {
                                let mut dlg = rfd::FileDialog::new().set_title(t("Schlüsseldatei", "Key file"));
                                if let Some(dir) = std::path::Path::new(app.lock_keyfile.trim()).parent().filter(|d| d.is_dir()) {
                                    dlg = dlg.set_directory(dir);
                                }
                                if let Some(p) = dlg.pick_file() {
                                    app.lock_keyfile = p.display().to_string();
                                }
                            }
                            rk
                        })
                        .inner,
                    )
                } else {
                    None
                };
                // Enter erst prüfen, dann den Fokus zurückholen: andersherum hätte das Feld den per
                // Enter abgegebenen Fokus schon wieder und `lost_focus` meldet nie etwas
                if std::iter::once(&rp).chain(rk.as_ref()).any(|r| r.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    go = true;
                }
                if ui.memory(|m| m.focused().is_none()) {
                    rp.request_focus();
                }
                if let Some(e) = &app.lock_error {
                    ui.colored_label(pal.danger, e.as_str());
                }
            }
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui_util::icon_button(ui, Glyph::Lock, t("Entsperren", "Unlock"), true).clicked() {
                    go = true;
                }
                exit_button(ui);
            });
            if go {
                app.unlock_submit();
            }
        });
    });
}

/// Anmeldebildschirm einer Datenbank: Konto, Kennwort, Schlüsseldatei, dazu der OTP-Code, sobald
/// die Anmeldung danach fragt. Fehlt bei einer gemerkten Server-Datenbank nur der Code, ist nur
/// das OTP-Feld bedienbar. Angemeldet wird im Hintergrund (Argon2 dauert spürbar), solange ist der
/// Knopf gesperrt.
fn login_screen(app: &mut App, ui: &mut Ui) {
    let pal = app.pal;
    let pending = app.login_pending.is_some();
    let Some((index, need_otp, only_otp)) = app.login.as_ref().map(|l| (l.index, l.need_otp, l.need_otp && l.kek.is_some())) else { return };
    // Konto, Kennwort, Schlüsseldatei und Merken
    let fields = !pending && !only_otp;
    let name = app.db_reg.list.get(index).map(|e| e.name.clone()).unwrap_or_default();
    // Datenbank auf dem Server: Adresse darunter, im Hintergrund wird verbunden
    let url = app.db_reg.list.get(index).map(|e| e.url.clone()).unwrap_or_default();
    // Beim Start oder ohne geöffnete Datenbank gibt es keine bisherige: eine aus der Liste wählen
    let others: Vec<(usize, String)> = if app.placeholder {
        app.db_reg.list.iter().enumerate().filter(|(i, _)| *i != index).map(|(i, e)| (i, e.name.clone())).collect()
    } else {
        Vec::new()
    };
    let can_go_back = !app.placeholder;
    let rect = ui.max_rect();
    let mut go = false;
    let mut cancel: Option<Option<usize>> = None;
    let h = if need_otp { 380.0 } else { 330.0 };
    ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_center_size(rect.center(), vec2(440.0, h))), |ui| {
        egui::Frame::new().fill(pal.panel).stroke(Stroke::new(1.0, pal.border)).inner_margin(egui::Margin::same(16)).show(ui, |ui| {
            let Some(l) = app.login.as_mut() else { return };
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                icons::paint(ui.painter(), r, Glyph::Lock, pal.dark);
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(format!("{} \"{name}\"", t("Datenbank", "Database"))).size(16.0).color(pal.label_blue));
                    if !url.is_empty() {
                        ui.label(egui::RichText::new(url.as_str()).color(pal.text_weak));
                    }
                });
            });
            ui.add_space(10.0);
            let w = 400.0;
            ui.label(t("Konto", "Account"));
            let ru = ui.add_enabled(fields, egui::TextEdit::singleline(&mut l.user).desired_width(w));
            ui.add_space(4.0);
            ui.label(t("Kennwort", "Password"));
            let rp = crate::ui_util::password_edit(ui, &mut l.password, w, fields, None);
            ui.add_space(4.0);
            ui.label(t("Schlüsseldatei (leer = keine)", "Key file (empty = none)"));
            let rk = ui.horizontal(|ui| {
                let rk = ui.add_enabled(fields, egui::TextEdit::singleline(&mut l.keyfile).desired_width(w - 110.0));
                if ui.add_enabled(fields, egui::Button::new(t("Durchsuchen...", "Browse...")).min_size(vec2(102.0, 20.0))).clicked() {
                    let mut dlg = rfd::FileDialog::new().set_title(t("Schlüsseldatei", "Key file"));
                    if let Some(dir) = std::path::Path::new(l.keyfile.trim()).parent().filter(|d| d.is_dir()) {
                        dlg = dlg.set_directory(dir);
                    }
                    if let Some(p) = dlg.pick_file() {
                        l.keyfile = p.display().to_string();
                    }
                }
                rk
            })
            .inner;
            let ro = need_otp.then(|| {
                ui.add_space(4.0);
                ui.label(t("OTP-Code", "OTP code"));
                ui.add_enabled(!pending, egui::TextEdit::singleline(&mut l.otp).desired_width(120.0))
            });
            ui.add_space(4.0);
            ui.add_enabled(fields, egui::Checkbox::new(&mut l.remember, t("Auf diesem PC merken", "Remember on this PC")));
            // Enter in einem der Felder meldet an wie der Knopf. Erst danach den Fokus neu setzen:
            // sonst holt sich das Kennwortfeld den eben per Enter abgegebenen Fokus im selben Bild
            // zurück und `lost_focus` meldet nie etwas.
            if !pending && [&ru, &rp, &rk].into_iter().chain(ro.as_ref()).any(|r| r.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            if !pending {
                match &ro {
                    // Fragt die Anmeldung eben nach dem Code, geht der Fokus einmal dorthin
                    Some(ro) if std::mem::take(&mut l.focus_otp) || (only_otp && ui.memory(|m| m.focused().is_none())) => ro.request_focus(),
                    _ if ui.memory(|m| m.focused().is_none()) => {
                        if l.user.trim().is_empty() { ru.request_focus() } else { rp.request_focus() }
                    }
                    _ => {}
                }
            }
            if let Some(e) = &l.error {
                ui.add_space(4.0);
                ui.colored_label(pal.danger, e.as_str());
            }
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = match (pending, url.is_empty()) {
                    (false, _) => t("Anmelden", "Sign in"),
                    (true, true) => t("Anmelden ...", "Signing in ..."),
                    (true, false) => t("Verbinde mit Server ...", "Connecting to server ..."),
                };
                if ui_util::icon_button(ui, Glyph::Lock, label, !pending).clicked() {
                    go = true;
                }
                // Ohne bisherige Datenbank (Start, keine geöffnet) und ohne Auswahl: keine Datenbank
                if can_go_back || others.is_empty() {
                    if ui.add_enabled(!pending, egui::Button::new(t("Andere Datenbank", "Other database")).min_size(vec2(0.0, 22.0))).clicked() {
                        cancel = Some(None);
                    }
                } else {
                    ui.add_enabled_ui(!pending, |ui| {
                        ui.menu_button(t("Andere Datenbank", "Other database"), |ui| {
                            for (i, n) in &others {
                                if ui.button(n.as_str()).clicked() {
                                    cancel = Some(Some(*i));
                                    ui.close();
                                }
                            }
                            ui.separator();
                            if ui.button(t("Keine Datenbank öffnen", "Open no database")).clicked() {
                                cancel = Some(None);
                                ui.close();
                            }
                        });
                    });
                }
                // Auch während der Anmeldung: hängt sie am Server, kommt man so trotzdem weg
                exit_button(ui);
            });
        });
    });
    if go && !pending {
        app.login_submit();
    }
    if let Some(other) = cancel {
        if let Err(e) = app.login_cancel(other) {
            app.error(t("Datenbank wechseln", "Switch database"), &e);
        }
    }
}

/// "Beenden" ganz links in der Knopfzeile von Anmelde- und Sperrbildschirm (aufgerufen im
/// Layout von rechts nach links, nach den anderen Knöpfen), wie Datei > Beenden.
fn exit_button(ui: &mut Ui) {
    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
        if ui_util::icon_button(ui, Glyph::Exit, t("Beenden", "Exit"), true).clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    });
}

/// Kontextmenü eines Sitzungstabs (je Protokoll).
fn session_tab_menu(app: &mut App, ui: &mut Ui, id: u64) {
    let Some(s) = app.sessions.get(id) else { return };
    let proto = s.spec.protocol;
    let hwnd = s.hwnd;
    let spec = s.spec.clone();
    let embedded = s.embed;
    let is_web = s.is_web();
    #[cfg(windows)]
    let is_rdp_ax = s.rdp.is_some();
    #[cfg(not(windows))]
    let is_rdp_ax = false;
    // VNC im eingebauten Viewer: kein fremdes Fenster, an das Tastenfolgen gehen könnten
    #[cfg(windows)]
    let is_vnc_view = s.vnc.is_some();
    #[cfg(not(windows))]
    let is_vnc_view = false;
    #[cfg(windows)]
    let is_term = s.term.is_some();
    #[cfg(not(windows))]
    let is_term = false;
    match proto {
        Protocol::Rdp => {
            if mi(ui, Glyph::User, t("Abmelden", "Log off")) {
                if let Err(e) = app.logoff_session(id) {
                    app.error(t("Abmelden", "Log off"), &e);
                }
            }
            if mi_enabled(ui, Glyph::Monitor, t("Vollbild", "Full screen"), hwnd.is_some()) {
                // Steuerelement: eigenes Vollbild im Sitzungsfenster (aus dem Tab gelöst, zurück
                // per "Wiederherstellen" der Leiste)
                if is_rdp_ax {
                    app.sessions.fullscreen(id);
                }
                if let Some(h) = hwnd.filter(|_| !is_rdp_ax) {
                    app.sessions.undock(id);
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        crate::winutil::send_keys(h, "^%{CANCEL}");
                    });
                }
            }
            // mstsc kann mehrere Monitore nur beim Verbinden: mit der gewählten Art neu verbinden
            for art in [RdpDisplay::FullscreenMulti, RdpDisplay::FullscreenAll] {
                if mi_enabled(ui, Glyph::Monitor, tk(art.key()), hwnd.is_some()) {
                    let mut sp = spec.clone();
                    if let ProtoSettings::Rdp(r) = &mut sp.settings {
                        r.display = art;
                    }
                    let title = app.sessions.get(id).map(|s| s.title.clone()).unwrap_or_default();
                    app.sessions.close(id);
                    match app.sessions.start(sp, false) {
                        Ok(nid) => {
                            if let Some(s) = app.sessions.get_mut(nid) {
                                s.title = title;
                            }
                            app.tabs.push(Tab::Session { id: nid });
                            app.active_tab = app.tabs.len() - 1;
                        }
                        Err(e) => app.error(t("Verbindungsfehler", "Connection error"), &e),
                    }
                }
            }
        }
        // Eingebautes Terminal: Benutzer und Kennwort tippt es nie ein (es zeigt kein Kennwort)
        #[cfg(windows)]
        Protocol::Putty if is_term => term_tab_menu(app, ui, id),
        Protocol::Putty | Protocol::ExtApp => {
            if mi_enabled(ui, Glyph::User, t("Benutzer eingeben", "Type user name"), hwnd.is_some()) {
                if let Some(h) = hwnd {
                    let u = spec.login().0;
                    std::thread::spawn(move || crate::winutil::type_text(h, &[&u]));
                }
            }
            if mi_enabled(ui, Glyph::Key, t("Kennwort eingeben", "Type password"), hwnd.is_some()) {
                if let Some(h) = hwnd {
                    let p = spec.login().1;
                    std::thread::spawn(move || crate::winutil::type_text(h, &[&p]));
                }
            }
        }
        #[cfg(windows)]
        Protocol::Vnc if is_vnc_view => {
            let state = app.sessions.vnc_mut(id).map(|v| (v.connected(), v.view_only()));
            let (connected, view_only) = state.unwrap_or_default();
            if mi_enabled(ui, Glyph::Keyboard, t("Strg+Alt+Entf senden", "Send Ctrl+Alt+Del"), connected && !view_only) {
                if let Some(v) = app.sessions.vnc_mut(id) {
                    v.ctrl_alt_del();
                }
                app.sessions.request_focus(id);
            }
            let eye = if view_only { Glyph::Check } else { Glyph::Eye };
            if mi(ui, eye, t("Nur ansehen", "View only")) {
                if let Some(v) = app.sessions.vnc_mut(id) {
                    v.set_view_only(!view_only);
                }
                app.sessions.request_focus(id);
            }
            if mi(ui, Glyph::Refresh, t("Neu verbinden", "Reconnect")) {
                app.sessions.vnc_reconnect(id);
            }
        }
        Protocol::Vnc => {
            if mi_enabled(ui, Glyph::Copy, t("Zwischenablage senden (Text)", "Send clipboard (text)"), hwnd.is_some()) {
                if let (Some(h), Some(text)) = (hwnd, clipboard_text()) {
                    std::thread::spawn(move || crate::winutil::type_text(h, &[&text]));
                }
            }
        }
        Protocol::Sftp | Protocol::Ftp | Protocol::WebDav => {
            #[cfg(windows)]
            if mi(ui, Glyph::Refresh, t("Neu verbinden", "Reconnect")) {
                app.sessions.transfer_reconnect(id);
            }
        }
        Protocol::Web => {
            #[cfg(windows)]
            if is_web && mi(ui, Glyph::Refresh, t("Aktualisieren", "Reload")) {
                if let Some(w) = app.sessions.get(id).and_then(|s| s.web.as_ref()) {
                    w.reload();
                }
            }
            #[cfg(windows)]
            if let Some(w) = app.sessions.get_mut(id).and_then(|s| s.web.as_mut()) {
                let on = w.bar_shown();
                if mi(ui, Glyph::Globe, if on { t("Adressleiste ausblenden", "Hide address bar") } else { crate::webbar::show_label() }) {
                    w.show_bar(!on);
                }
            }
            #[cfg(windows)]
            // Für Leser aus: füllt auf jeder Seite, auch auf fremden Hosts (Leser-Sperre)
            if is_web && mi_enabled(ui, Glyph::Key, t("BN & KW setzen", "Fill user & password"), spec.may_reveal) {
                if let Some(w) = app.sessions.get(id).and_then(|s| s.web.as_ref()) {
                    w.fill_login(&spec);
                }
            }
            if let Some(code) = crate::otp::current_code(&spec.cred_extra.otp_secret) {
                if mi(ui, Glyph::Copy, t("OTP-Code kopieren", "Copy OTP code")) {
                    ui.ctx().copy_text(code);
                }
            }
        }
    }
    #[cfg(windows)]
    if crate::transfer::files_spec(&spec).is_some() && mi(ui, Glyph::Transfer, t("Dateien öffnen", "Open files")) {
        app.open_files_for(&spec);
    }
    let seqs: Vec<KeySequence> = app.keyseqs.iter().filter(|k| k.protocol.map(|p| p == proto).unwrap_or(true)).cloned().collect();
    if !seqs.is_empty() && takes_keyseq(app, id) {
        submenu(ui, Glyph::Keyboard, t("Tastenfolgen", "Key sequences"), true, |ui| {
            ui.set_min_width(170.0);
            for k in seqs {
                if ui.button(&k.name).on_hover_text(&k.description).clicked() {
                    send_keyseq_session(app, id, &k);
                    ui.close();
                }
            }
        });
    }
    ui.separator();
    // RDP über das Steuerelement braucht kein fremdes Fenster: lösen und zurückholen gehen ohne
    let detached = app.sessions.is_detached(id);
    // Art "Vollbild" läuft über das eigene Vollbild im Sitzungsfenster: zurück im Tab lässt sie
    // sich lösen wie jede andere, im Fenster heißt Maximieren dann wieder Vollbild
    let can_undock = if is_rdp_ax { embedded && !detached } else { embedded && hwnd.is_some() };
    if can_undock && app.cfg_bool("AllowEndUserDocking") && mi(ui, Glyph::AppWindow, t("Als eigenes Fenster lösen", "Undock to own window")) {
        app.sessions.undock(id);
    }
    if detached && mi(ui, Glyph::TabSwap, t("In Tab zurückholen", "Return to tab")) {
        app.sessions.redock(id);
    }
    if mi(ui, Glyph::Close, t("Schließen", "Close")) {
        if let Some(i) = app.tabs.iter().position(|t| matches!(t, Tab::Session { id: x } if *x == id)) {
            app.close_tab(i);
        }
    }
}

/// Kontextmenü des Tabs eines eingebauten Terminals
#[cfg(windows)]
fn term_tab_menu(app: &mut App, ui: &mut Ui, id: u64) {
    // Einfügen geht an das Terminal im aktiven Tab, also nur dort
    let active = app.active_session() == Some(id);
    let Some(tt) = app.sessions.term_mut(id) else { return };
    let (selection, shell, running) = (tt.has_selection(), tt.shell().is_some(), tt.running() && active);
    if mi(ui, Glyph::Refresh, t("Neu verbinden", "Reconnect")) {
        app.sessions.term_reconnect(id);
        return;
    }
    if mi_enabled(ui, Glyph::Copy, t("Kopieren", "Copy"), selection) {
        tt.copy(ui.ctx());
    }
    // Der Text kommt im nächsten Bild als Einfügen in die Ansicht, die dafür den Fokus holt
    if mi_enabled(ui, Glyph::Open, t("Einfügen", "Paste"), running) {
        tt.want_focus();
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    }
    if mi_enabled(ui, Glyph::Check, t("Alles markieren", "Select all"), shell) {
        tt.select_all();
    }
    if mi_enabled(ui, Glyph::Clear, t("Zurückscrollen leeren", "Clear scrollback"), shell) {
        tt.clear_scrollback();
    }
}

pub fn clipboard_text() -> Option<String> {
    // Gerade von einem anderen Programm belegt: kurz warten
    for _ in 0..5 {
        if let Ok(text) = crate::winutil::clipboard_read() {
            return text.map(|s| s.trim_end().to_string()).filter(|s| !s.is_empty());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    None
}

/// Lassen sich Tastenfolgen an diese Sitzung senden? RDP über das Steuerelement und alles mit einem
/// Programmfenster; Webseiten und der eingebaute VNC-Viewer haben keines.
fn takes_keyseq(app: &App, sid: u64) -> bool {
    let Some(s) = app.sessions.get(sid) else { return false };
    #[cfg(windows)]
    if s.rdp.is_some() {
        return true;
    }
    s.hwnd.is_some()
}

/// Tastenfolge an eine Sitzung senden.
pub fn send_keyseq_session(app: &mut App, sid: u64, k: &KeySequence) {
    // RDP im Tab: über SendKeys des Steuerelements direkt in die Sitzung. SendInput ginge an den
    // Container, Win-Kombinationen landeten auf dem eigenen Rechner.
    #[cfg(windows)]
    if let Some(rdp) = app.sessions.get_mut(sid).and_then(|s| s.rdp.as_mut()) {
        let spec = rdp.spec().clone();
        let (steps, missing) = crate::tabs::keyseq::plan_scancodes(&k.sequence, &spec);
        if !rdp.send_steps(steps) {
            app.error(t("Tastenfolge", "Key sequence"), t("Die Sitzung ist noch nicht angemeldet.", "The session is not signed in yet."));
            return;
        }
        if !missing.is_empty() {
            let chars: String = missing.iter().collect();
            app.log("Warning", &format!("{}: {chars}", t("Zeichen ohne Taste auf diesem Tastaturlayout, nicht gesendet", "Characters without a key on this keyboard layout, not sent")), "Remoteject.Session.SendKeys");
        }
        app.log("Info", &format!("{} -> {}", t("Tastenfolge gesendet", "Key sequence sent"), k.name), "Remoteject.Session.SendKeys");
        return;
    }
    let Some(s) = app.sessions.get(sid) else { return };
    let Some(h) = s.hwnd else { return };
    let spec = s.spec.clone();
    let seq = k.sequence.clone();
    std::thread::spawn(move || crate::tabs::keyseq::send(h, &seq, &spec));
    app.log("Info", &format!("{} -> {}", t("Tastenfolge gesendet", "Key sequence sent"), k.name), "Remoteject.Session.SendKeys");
}

/// Symbol eines Tabs: eingebautes Symbol (Ansichten) oder Icon-ID wie im Baum (Sitzungen).
enum TabIcon {
    Glyph(Glyph),
    Id(String),
}

/// Icon einer Sitzung im Tab: das der Verbindung wie im Baum, ohne Verbindung (Quick Connect)
/// oder ohne eigenes Icon das des Protokolls.
fn session_icon(app: &App, spec: &crate::session::LaunchSpec) -> String {
    app.conn_icon(&spec.conn_id, spec.protocol)
}

#[cfg(test)]
mod tests {
    use super::*;
    use frameject::titlebar::HEIGHT;

    /// Löschen wie nach "Ja" in der Rückfrage.
    fn delete_now(app: &mut App, n: &Node) {
        let seen = app.live_below(n);
        app.delete_undoable(n, seen);
    }

    fn copied(app: &mut App, id: &str, target: &str) -> String {
        let nid = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let put = nid.clone();
        copy_connection(app, id, target, move |_, id| *put.borrow_mut() = id.into());
        let nid = nid.borrow().clone();
        assert!(!nid.is_empty(), "Kopie");
        nid
    }

    /// Ein Bild der Oberfläche ohne Fenster, mit diesen Eingaben.
    fn frame(app: &mut App, events: Vec<egui::Event>) {
        let ctx = app.ctx.clone();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), events, ..Default::default() };
        // Ohne Renderer: Texturänderungen verwerfen, sonst meldet epaint sie beim Fallenlassen
        ctx.run_ui(raw, |ui| super::ui(app, ui)).textures_delta.clear();
    }

    fn enter() -> egui::Event {
        egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    /// Programm mit leerem Testordner als Datenordner, darin `test.rdpdb` angemeldet
    /// (`testutil::open_app`; die Sperre gilt, solange die Rückgabe lebt).
    fn app_in(dir_name: &str) -> (App, std::path::PathBuf, std::sync::MutexGuard<'static, ()>) {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-ui-{}-{dir_name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = crate::testutil::open_app(&dir);
        (app, dir, g)
    }

    /// Enter im Kennwortfeld der Anmeldung meldet an wie der Knopf, nicht während einer
    /// laufenden Anmeldung.
    #[test]
    fn enter_submits_login() {
        let (mut app, dir, _g) = app_in("enter-login");
        let i = app.db_reg.add(&dir.join("fehlt.rdpdb"), "IT", "admin", "", &dir);
        app.login = Some(crate::app::LoginState { index: i, user: "admin".into(), keyfile: String::new(), password: "pw-test-1".into(), error: None, remember: false, auto: false, ..Default::default() });
        app.locked = true;
        // Erst Bilder ohne Eingabe: das Kennwortfeld bekommt den Fokus
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        assert!(app.login_pending.is_none());
        frame(&mut app, vec![enter()]);
        assert!(app.login_pending.is_some(), "Enter meldet an");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Mittelpunkt eines Bedienelements nach seiner Beschriftung (über accesskit).
    fn center_of(app: &mut App, label: &str) -> Option<egui::Pos2> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| super::ui(app, ui));
        out.textures_delta.clear();
        let upd = out.platform_output.accesskit_update?;
        upd.nodes.iter().filter(|(_, n)| n.label() == Some(label) || n.value() == Some(label)).filter_map(|(_, n)| n.bounds()).find(|b| b.x1 - b.x0 > 1.0).map(|b| pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32))
    }

    /// Ansicht im Tab, nur mit Titel.
    struct NamedTab(String);

    impl crate::app::TabView for NamedTab {
        fn title(&self) -> String {
            self.0.clone()
        }
        fn glyph(&self) -> Glyph {
            Glyph::Monitor
        }
        fn ui(&mut self, _ui: &mut Ui, _app: &mut App) {}
    }

    /// Ansicht im Tab mit offenem eigenem Dialog (`TabView::captures_keys`).
    struct CapturingTab;

    impl crate::app::TabView for CapturingTab {
        fn title(&self) -> String {
            "Dialog offen".into()
        }
        fn glyph(&self) -> Glyph {
            Glyph::Monitor
        }
        fn ui(&mut self, _ui: &mut Ui, _app: &mut App) {}
        fn captures_keys(&self) -> bool {
            true
        }
    }

    /// Taste mit gedrückten Umschaltern: `i.modifiers` folgt `ModifiersChanged`, nicht der Taste.
    /// Im Bild danach sind die Umschalter wieder los.
    fn frame_mods(app: &mut App, k: egui::Key, modifiers: egui::Modifiers) {
        frame(app, vec![egui::Event::ModifiersChanged(modifiers), key(k, modifiers)]);
        frame(app, vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)]);
    }

    /// Hat die Ansicht im aktiven Tab einen eigenen Dialog offen, holt Strg+F nicht die Suche und
    /// F2 benennt im Baum nichts um; ohne Dialog wirken beide.
    #[test]
    fn view_dialog_keeps_global_keys() {
        let (mut app, dir, _g) = app_in("view-keys");
        let id = add_server(&mut app);
        let ctrl = egui::Modifiers::CTRL;
        let search = |app: &App| app.ctx.memory(|m| m.has_focus(egui::Id::new("search_box")));
        app.open_tab(Box::new(CapturingTab));
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        app.selected = Some(Node::Conn(id.clone()));
        app.tree_focus = true;
        frame_mods(&mut app, egui::Key::F, ctrl);
        assert!(!search(&app), "Strg+F gehört dem Dialog");
        frame(&mut app, vec![key(egui::Key::F2, egui::Modifiers::NONE)]);
        assert!(app.rename.is_none(), "F2 gehört dem Dialog");
        // Gegenprobe ohne den Tab
        app.tabs.clear();
        app.active_tab = 0;
        app.tree_focus = true;
        frame(&mut app, vec![key(egui::Key::F2, egui::Modifiers::NONE)]);
        assert!(app.rename.is_some(), "F2 ohne Dialog");
        app.rename = None;
        frame_mods(&mut app, egui::Key::F, ctrl);
        assert!(search(&app), "Strg+F ohne Dialog");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Tabs mit der Ansicht SSH-Schlüssel
    fn ssh_tabs(app: &App) -> usize {
        app.tabs.iter().filter(|t| matches!(t, Tab::View(v) if v.key() == crate::tabs::ssh_keys::KEY)).count()
    }

    /// Der Wurzelordner heißt im Baum in jeder Sprache passend, umbenannt überall gleich.
    #[test]
    fn root_folder_speaks_the_language() {
        let (_g, mut app) = crate::testutil::demo_app("rootname", None);
        let name = |app: &App| {
            let mut rows = Vec::new();
            collect_top(app, ROOT_FOLDER, &mut rows);
            rows[0].name.clone()
        };
        assert_eq!(name(&app), "Verbindungen");
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let english = name(&app);
        app.folders.iter_mut().find(|f| f.id == ROOT_FOLDER).unwrap().name = "Firma".into();
        let own = name(&app);
        crate::i18n::set_lang(crate::i18n::Lang::De);
        assert_eq!((english.as_str(), own.as_str()), ("Connections", "Firma"));
    }

    /// Optionen > SSH-Schlüssel steht direkt unter Externe Anwendungen, ist auch für Leser
    /// bedienbar und öffnet beim zweiten Klick keinen zweiten Tab.
    #[test]
    fn ssh_keys_menu_for_readers_once() {
        let (_g, mut app) = crate::testutil::demo_app("sshmenu", Some("leser"));
        assert!(!app.is_admin() && !app.can_edit(), "als Leser angemeldet");
        // Nur der Menüpunkt trägt die Beschriftung
        app.set_cfg_bool("ToolbarSshKeys", false);
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let label = t("SSH-Schlüssel", "SSH keys");
        for round in 0..2 {
            let options = center_of(&mut app, t("Optionen", "Options")).expect("Menü Optionen");
            click_at(&mut app, options);
            let ext = center_of(&mut app, t("Externe Anwendungen", "External applications")).expect("Externe Anwendungen");
            // Ab der zweiten Runde trägt auch der Tab die Beschriftung: der Menüpunkt liegt unter dem Menü
            let item = bounds_with_label(&mut app, label).into_iter().map(|r| r.center()).find(|c| c.y > ext.y && (c.x - ext.x).abs() < 120.0).expect("Menüpunkt SSH-Schlüssel");
            let keys = center_of(&mut app, t("Tastenfolgen", "Key sequences")).expect("Tastenfolgen");
            assert!(ext.y < item.y && item.y < keys.y && item.y - ext.y < 30.0, "direkt unter Externe Anwendungen: {ext:?} {item:?} {keys:?}");
            click_at(&mut app, item);
            frame(&mut app, Vec::new());
            assert_eq!(ssh_tabs(&app), 1, "Runde {round}: genau ein Tab");
            assert!(matches!(app.tabs.get(app.active_tab), Some(Tab::View(v)) if v.key() == crate::tabs::ssh_keys::KEY), "Runde {round}: vorn");
            if round == 0 {
                app.open_tab(Box::new(NamedTab("Anderer".into())));
            }
        }
    }

    /// Der Knopf SSH-Schlüssel steht ab Werk direkt hinter OTP, öffnet den Tab (auch für Leser)
    /// und holt ihn beim zweiten Klick nur nach vorn.
    #[test]
    fn ssh_keys_toolbar_button() {
        let (_g, mut app) = crate::testutil::demo_app("sshbutton", Some("leser"));
        app.set_cfg_bool("ToolbarQuickConnect", false);
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let label = t("SSH-Schlüssel", "SSH keys");
        let button = bounds_with_label(&mut app, label);
        let otp = bounds_with_label(&mut app, "OTP");
        assert_eq!((button.len(), otp.len()), (1, 1), "ab Werk in der Leiste");
        assert!(button[0].left() > otp[0].right() && button[0].left() - otp[0].right() < 10.0, "neben OTP: {otp:?} {button:?}");
        for _ in 0..2 {
            click_at(&mut app, button[0].center());
            frame(&mut app, Vec::new());
            assert_eq!(ssh_tabs(&app), 1);
            app.open_tab(Box::new(NamedTab("Anderer".into())));
        }
    }

    /// Volle Tableiste: ein Tab steht ganz vor dem Pfeil oder gar nicht (nie darunter), und der
    /// aktive ist immer zu sehen, auch wenn er über den Pfeil gewählt wurde. Wählt man danach einen
    /// sichtbaren, bleibt die Leiste stehen; ist wieder Platz, rückt sie zurück.
    #[test]
    fn tab_strip_stops_before_list_arrow() {
        let (mut app, dir, _g) = app_in("tab-kante");
        let name = |i: usize| format!("SRV-TEST{i:02}");
        for i in 0..40 {
            app.open_tab(Box::new(NamedTab(name(i))));
        }
        let arrow = bounds_with_label(&mut app, t("Alle Tabs", "All tabs"));
        assert_eq!(arrow.len(), 1, "Pfeil");
        let arrow = arrow[0];
        let visible = |app: &mut App| -> Vec<(usize, Rect)> {
            (0..40).filter_map(|i| bounds_with_label(app, &name(i)).first().map(|r| (i, *r))).collect()
        };
        let check = |app: &mut App, active: usize| -> Vec<usize> {
            app.active_tab = active;
            frame(app, Vec::new());
            let v = visible(app);
            assert!(v.iter().any(|(i, _)| *i == active), "aktiver Tab {active} zu sehen: {v:?}");
            for (i, r) in &v {
                assert!(r.right() <= arrow.left(), "Tab {i} ragt unter den Pfeil: {r:?} / {arrow:?}");
            }
            assert!(v.len() > 1 && v.len() < 40, "{v:?}");
            v.iter().map(|(i, _)| *i).collect()
        };
        let first = check(&mut app, 0);
        assert_eq!(first[0], 0);
        let last = check(&mut app, 39);
        assert_eq!(*last.last().unwrap(), 39, "rückt so weit wie nötig");
        // Ein sichtbarer Tab weiter links: die Leiste springt nicht
        assert_eq!(check(&mut app, last[1]), last);
        check(&mut app, 20);
        // Tabs geschlossen, alles passt wieder: von vorne
        app.tabs.truncate(3);
        app.active_tab = 2;
        frame(&mut app, Vec::new());
        assert_eq!(visible(&mut app).iter().map(|(i, _)| *i).collect::<Vec<_>>(), [0, 1, 2]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Flächen aller sichtbaren Knoten mit dieser Beschriftung (Bildschirmleser-Baum), im Fenster 1200x800.
    fn bounds_with_label(app: &mut App, label: &str) -> Vec<Rect> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| super::ui(app, ui));
        out.textures_delta.clear();
        let Some(upd) = out.platform_output.accesskit_update else { return Vec::new() };
        upd.nodes
            .iter()
            .filter(|(_, n)| n.label() == Some(label))
            .filter_map(|(_, n)| n.bounds())
            .filter(|b| b.x1 - b.x0 > 1.0)
            .map(|b| Rect::from_min_max(pos2(b.x0 as f32, b.y0 as f32), pos2(b.x1 as f32, b.y1 as f32)))
            .collect()
    }

    /// Der Tab einer Sitzung zeigt das Icon ihrer Verbindung wie der Baum; ohne Verbindung
    /// (Quick Connect) oder ohne eigenes Icon das des Protokolls.
    #[test]
    fn tab_shows_connection_icon() {
        let (_g, mut app) = crate::testutil::demo_app("tabicon", None);
        let i = app.conns.iter().position(|c| !c.deleted && c.protocol == Protocol::Rdp).unwrap();
        app.conns[i].icon = crate::icons::ICON_VNC.to_string();
        let c = app.conns[i].clone();
        let spec = app.build_spec(&c, None);
        assert_eq!(super::session_icon(&app, &spec), crate::icons::ICON_VNC, "eigenes Icon der Verbindung");
        app.conns[i].icon.clear();
        assert_eq!(super::session_icon(&app, &spec), crate::icons::ICON_RDP, "ohne Icon das des Protokolls");
        let mut quick = spec.clone();
        quick.conn_id.clear();
        assert_eq!(super::session_icon(&app, &quick), crate::icons::ICON_RDP, "Quick Connect");
    }

    /// Aufgeklappter Baum über einer Sitzung im Tab: die Sitzung wird ausgeblendet (ihr Fenster
    /// läge sonst über dem Flyout, sichtbar bliebe nur dessen Kopfzeile). Zugeklappt nicht.
    #[test]
    fn tree_flyout_cuts_out_sessions() {
        let (mut app, _dir, _g) = app_in("flyout_block");
        app.set_cfg("ConnectionTreeState", "DockLeftAutoHide");
        // wie die Hauptschleife: zu Beginn jedes Bilds zurücksetzen, `ui` setzt es neu
        let mut tick = |app: &mut App| {
            app.popup_open = false;
            frame(app, Vec::new());
            (app.sessions_blocked(), app.session_cutouts())
        };
        app.tree_peek = true;
        let (blocked, cut) = tick(&mut app);
        assert!(!blocked, "Flyout offen: Sitzungen bleiben sichtbar");
        assert!(!cut.is_empty(), "Flyout offen: seine Fläche ausgeschnitten");
        app.tree_peek = false;
        tick(&mut app);
        let (blocked, cut) = tick(&mut app);
        assert!(!blocked && cut.is_empty(), "Flyout zu: nichts ausgeschnitten {cut:?}");
    }

    /// Eingeklappter Baum: das aufgeklappte Flyout beginnt auf Höhe der Oberkante des Reiters
    /// (unter der Werkzeugleiste, mit und ohne sie) und endet über der Statusleiste.
    #[test]
    fn tree_flyout_between_toolbar_and_status() {
        let (mut app, dir, _g) = app_in("flyout");
        app.set_cfg("ConnectionTreeState", "DockLeftAutoHide");
        app.set_cfg_bool("MainToolbar", true);
        app.set_cfg_bool("ShowStatusStrip", true);
        for toolbar in [true, false] {
            app.set_cfg_bool("ShowToolbar", toolbar);
            app.tree_peek = true;
            let toolbar_bottom = bounds_with_label(&mut app, "Neue Verbindung").iter().map(|r| r.bottom()).fold(0.0, f32::max);
            assert_eq!(toolbar_bottom > 0.0, toolbar, "Knopf der Werkzeugleiste sichtbar: {toolbar}");
            // Lagen von Widgets meldet egui aus dem vorigen Bild
            frame(&mut app, Vec::new());
            assert!(app.tree_peek, "ohne Maus bleibt es offen");
            let peek = app.ctx.memory(|m| m.area_rect(egui::Id::new("tree_peek"))).expect("Flyout gezeichnet");
            let tab_top = app.ctx.read_response(egui::Id::new("tree_strip_tab")).expect("Reiter").rect.top();
            assert!((peek.top() - tab_top).abs() < 0.5, "Werkzeugleiste {toolbar}: Flyout {peek:?} beginnt nicht am Reiter ({tab_top})");
            assert!(peek.top() >= toolbar_bottom, "Flyout {peek:?} ragt in die Werkzeugleiste (unten bei {toolbar_bottom})");
            let status_top = bounds_with_label(&mut app, t("Letzte Meldung:", "Last message:")).iter().map(|r| r.top()).fold(f32::MAX, f32::min);
            assert!(peek.bottom() <= status_top, "Flyout {peek:?} ragt in die Statusleiste (oben bei {status_top})");
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn click_at(app: &mut App, p: egui::Pos2) {
        frame(app, vec![egui::Event::PointerMoved(p)]);
        frame(app, vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }]);
        frame(app, vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]);
    }

    /// Werkzeugleiste: "Benutzer" öffnet die Benutzerverwaltung, nur für Administratoren; bei
    /// Bearbeiter und Leser fehlt der Knopf. Ohne Beschriftung heißt er wie das Fenster.
    #[test]
    fn toolbar_users_button_for_admins() {
        let label = t("Benutzer", "Users");
        for (user, shown) in [(None, true), (Some("bearbeiter"), false), (Some("leser"), false)] {
            let (_g, mut app) = crate::testutil::demo_app("tbusers", user);
            app.set_cfg_bool("ShowToolbar", true);
            app.set_cfg_bool("MainToolbar", true);
            app.set_cfg_bool("ToolbarUsers", true);
            app.set_cfg_bool("ToolbarQuickConnect", false);
            for _ in 0..3 {
                frame(&mut app, Vec::new());
            }
            let p = center_of(&mut app, label);
            assert_eq!(p.is_some(), shown, "{user:?}");
            if let Some(p) = p {
                app.new_dialogs.clear();
                click_at(&mut app, p);
                assert_eq!(app.new_dialogs.len(), 1, "Klick öffnet Benutzerverwaltung");
                app.new_dialogs.clear();
                app.dialogs.clear();
                app.set_cfg_bool(super::TOOLBAR_LABELS_KEY, false);
                frame(&mut app, Vec::new());
                assert!(center_of(&mut app, label).is_none() && center_of(&mut app, t("Benutzerverwaltung", "User management")).is_some(), "nur Symbol: voller Name");
            }
        }
    }

    /// Einstellungen, Gruppeneinstellungen und Gruppenanmeldedaten lassen sich in die Leiste holen und öffnen ihren
    /// Dialog; ab Werk fehlen die beiden letzten wie Benutzerverwaltung, Einstellungen ist
    /// da.
    #[test]
    fn toolbar_optional_entries() {
        let (_g, mut app) = crate::testutil::demo_app("tbextra", None);
        app.set_cfg_bool("ToolbarQuickConnect", false);
        for (key, label) in [("ToolbarOptions", t("Einstellungen", "Settings")), ("ToolbarSettings", t("Gruppeneinstellungen", "Group settings")), ("ToolbarCredentials", t("Gruppenanmeldedaten", "Group credentials"))] {
            frame(&mut app, Vec::new());
            assert_eq!(center_of(&mut app, label).is_some(), key == "ToolbarOptions", "{label} ab Werk");
            app.set_cfg_bool(key, true);
            for _ in 0..2 {
                frame(&mut app, Vec::new());
            }
            let p = center_of(&mut app, label).unwrap_or_else(|| panic!("{label} in der Leiste"));
            app.new_dialogs.clear();
            click_at(&mut app, p);
            assert_eq!(app.new_dialogs.len(), 1, "{label} öffnet seinen Dialog");
            app.new_dialogs.clear();
            app.set_cfg_bool(key, false);
        }
        assert!(["ToolbarUsers", "ToolbarTabSwap"].iter().all(|k| crate::defaults::APP_DEFAULTS.contains(&(*k, "False"))));
    }

    /// Knöpfe der Werkzeugleiste nehmen Klicks an (die Fläche fürs Kontextmenü liegt darunter).
    #[test]
    fn toolbar_buttons_clickable() {
        let (mut app, dir, _g) = app_in("toolbar");
        app.set_cfg_bool("ShowToolbar", true);
        app.set_cfg_bool("MainToolbar", true);
        app.set_cfg_bool("ToolbarTabSwap", true);
        // Mit allen Knöpfen ist die Leiste bei 1200 Pixeln voll: Platz für die freie Fläche rechts
        app.set_cfg_bool("ToolbarQuickConnect", false);
        app.set_cfg_bool("ToolbarUsers", false);
        app.set_cfg_bool("ToolbarAudit", false);
        // Ab Werk plus Tabwechsel endet die Leiste bei etwa 1215 Pixeln: das Suchfeld weg
        app.set_cfg_bool("ToolbarSearch", false);
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        assert!(app.db_ready());
        let p = center_of(&mut app, t("Automatischer Tabwechsel", "Automatic tab switching")).expect("Knopf in der Werkzeugleiste");
        let before = app.tab_swap;
        click_at(&mut app, p);
        assert_ne!(app.tab_swap, before, "Klick auf den Knopf wirkt");
        // Rechtsklick auf die freie Fläche öffnet weiter das Kontextmenü
        let last = bounds_with_label(&mut app, t("Automatischer Tabwechsel", "Automatic tab switching"))[0];
        assert!(last.right() < 1160.0, "Leiste bei 1200 Pixeln voll: letzter Knopf endet bei {}", last.right());
        let free = pos2(1195.0, p.y);
        frame(&mut app, vec![egui::Event::PointerMoved(free)]);
        frame(&mut app, vec![egui::Event::PointerButton { pos: free, button: egui::PointerButton::Secondary, pressed: true, modifiers: egui::Modifiers::NONE }]);
        frame(&mut app, vec![egui::Event::PointerButton { pos: free, button: egui::PointerButton::Secondary, pressed: false, modifiers: egui::Modifiers::NONE }]);
        frame(&mut app, Vec::new());
        assert!(egui::Popup::is_any_open(&app.ctx), "Kontextmenü der Werkzeugleiste");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `ToolbarOrder`: Unbekanntes und Doppeltes fällt weg, Fehlendes kommt hinter seinen
    /// Vorgänger aus der Standardreihenfolge, ohne den hinten dran.
    #[test]
    fn toolbar_order_parsing() {
        assert_eq!(toolbar_order_from(""), TOOLBAR_KEYS.to_vec());
        assert_eq!(toolbar_order_from("Unsinn, ,"), TOOLBAR_KEYS.to_vec());
        let v = toolbar_order_from(" ToolbarTabSwap ,Unsinn,ToolbarLog,ToolbarTabSwap,,");
        assert_eq!(v[..5], ["ToolbarTabSwap", "ToolbarLog", "ToolbarSrvLog", "ToolbarAudit", "ToolbarScreenshot"], "hinter ToolbarLog, was ihm folgt");
        let before_log: Vec<&str> = TOOLBAR_KEYS.iter().copied().take_while(|k| *k != "ToolbarLog").collect();
        assert_eq!(v[5..], before_log[..], "ohne Vorgänger hinten dran, in der Standardreihenfolge");
        assert_eq!(v.len(), TOOLBAR_KEYS.len());
        // Alle Schalter samt Reihenfolge stehen in `databases.json` und wandern mit dem Konto
        for k in TOOLBAR_KEYS.iter().chain([&TOOLBAR_ORDER_KEY, &TOOLBAR_LABELS_KEY, &TOOLBAR_SIZE_KEY]) {
            assert!(crate::dbreg::GLOBAL_KEYS.contains(k), "{k} fehlt in GLOBAL_KEYS");
        }
    }

    /// Eine gespeicherte Reihenfolge von vor dem Knopf SSH-Schlüssel behält ihre Ordnung, der neue
    /// Knopf kommt direkt hinter OTP, wo immer der steht.
    #[test]
    fn toolbar_order_adds_new_key_after_otp() {
        let old: Vec<&str> = TOOLBAR_KEYS.iter().rev().copied().filter(|k| *k != "ToolbarSshKeys").collect();
        let v = toolbar_order_from(&old.join(","));
        let otp = old.iter().position(|k| *k == "ToolbarOtp").unwrap();
        let mut want = old.clone();
        want.insert(otp + 1, "ToolbarSshKeys");
        assert_eq!(v, want);
        let pos = |k: &str| TOOLBAR_KEYS.iter().position(|x| *x == k).unwrap();
        assert_eq!(pos("ToolbarSshKeys"), pos("ToolbarOtp") + 1, "ab Werk neben OTP");
        assert_eq!(toolbar_item("ToolbarSshKeys"), (Glyph::SshKey, t("SSH-Schlüssel", "SSH keys")), "wie der Menüpunkt");
        assert!(crate::defaults::APP_DEFAULTS.contains(&("ToolbarSshKeys", "True")), "ab Werk an");
    }

    /// Werkzeugleiste ab Werk: diese Reihenfolge, sichtbar nur Suche bis
    /// SSH-Schlüssel, Einstellungen, Logbuch, Serverlog und Screenshot. Die frühere Standardreihenfolge (gespeichert
    /// vor dem Knopf) behält ihre Ordnung und bekommt SSH-Schlüssel hinter OTP.
    #[test]
    fn toolbar_factory_defaults() {
        let order = [
            "ToolbarSearch", "ToolbarNewConnection", "ToolbarNewFolder", "ToolbarOverview", "ToolbarLock", "ToolbarOtp", "ToolbarSshKeys", "ToolbarUsers", "ToolbarOptions",
            "ToolbarSettings", "ToolbarCredentials", "ToolbarQuickConnect", "ToolbarLog", "ToolbarSrvLog", "ToolbarAudit", "ToolbarScreenshot", "ToolbarTabSwap",
        ];
        assert_eq!(TOOLBAR_KEYS, order);
        let on = ["ToolbarSearch", "ToolbarNewConnection", "ToolbarNewFolder", "ToolbarOverview", "ToolbarLock", "ToolbarOtp", "ToolbarSshKeys", "ToolbarOptions", "ToolbarLog", "ToolbarSrvLog", "ToolbarScreenshot"];
        for k in TOOLBAR_KEYS {
            let want = if on.contains(&k) { "True" } else { "False" };
            assert!(crate::defaults::APP_DEFAULTS.contains(&(k, want)), "{k} ab Werk {want}");
        }
        let before = "ToolbarSearch,ToolbarNewConnection,ToolbarNewFolder,ToolbarOverview,ToolbarLock,ToolbarUsers,ToolbarOptions,ToolbarSettings,ToolbarCredentials,ToolbarQuickConnect,ToolbarOtp,ToolbarLog,ToolbarSrvLog,ToolbarAudit,ToolbarScreenshot,ToolbarTabSwap";
        let mut want: Vec<&str> = before.split(',').collect();
        want.insert(11, "ToolbarSshKeys");
        assert_eq!(toolbar_order_from(before), want, "gespeicherte alte Reihenfolge bleibt, SSH hinter OTP");
    }

    /// Die Knöpfe stehen in der Reihenfolge aus `ToolbarOrder`, fehlende Einträge hinter ihrem
    /// Vorgänger oder dahinter, Plugin-Knöpfe ganz am Ende.
    #[test]
    fn toolbar_follows_order() {
        let (mut app, dir, _g) = app_in("toolbar-order");
        // Platz für alle übrigen Knöpfe samt Plugin bei 1200 Pixeln
        for key in ["ToolbarQuickConnect", "ToolbarSearch", "ToolbarSshKeys"] {
            app.set_cfg_bool(key, false);
        }
        app.set_cfg_bool("ToolbarTabSwap", true);
        app.db.set_enabled_plugins(&[crate::model::Plugin::PortScanner.file().to_string()]);
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let x = |app: &mut App, label: &str| center_of(app, label).unwrap_or_else(|| panic!("{label} in der Werkzeugleiste")).x;
        let (neu, sperren, log, tab) = (t("Neue Verbindung", "New connection"), t("Sperren", "Lock"), t("Logbuch", "Log book"), t("Automatischer Tabwechsel", "Automatic tab switching"));
        let xs: Vec<f32> = [neu, sperren, log, tab, "Port Scanner"].iter().map(|l| x(&mut app, l)).collect();
        assert!(xs.windows(2).all(|w| w[0] < w[1]), "Standardreihenfolge: {xs:?}");
        app.set_cfg(TOOLBAR_ORDER_KEY, "ToolbarTabSwap,Unsinn,ToolbarLog,ToolbarLock");
        frame(&mut app, Vec::new());
        let xs: Vec<f32> = [tab, log, sperren, neu, "Port Scanner"].iter().map(|l| x(&mut app, l)).collect();
        assert!(xs.windows(2).all(|w| w[0] < w[1]), "nach ToolbarOrder, der Rest dahinter: {xs:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reihenfolge und Schalter der Werkzeugleiste stehen in `databases.json`, nicht in der
    /// Datenbank, und gehen beim Anlegen einer weiteren Datenbank in deren Konto (Umstieg). Trägt
    /// eine Datenbank noch einen eigenen Wert, den die Liste nicht kennt, wird er einmal übernommen
    /// (`adopt_global`); danach zeigt jede Datenbank die Ansicht ihres Kontos, gespiegelt nach
    /// `databases.json`.
    #[test]
    fn toolbar_settings_follow_account() {
        let (mut app, dir, _g) = app_in("toolbar-global");
        app.set_cfg(TOOLBAR_ORDER_KEY, "ToolbarLog,ToolbarLock");
        app.set_cfg_bool("ToolbarLock", false);
        let reg = crate::dbreg::Registry::load(&dir);
        assert_eq!(reg.ui.get(TOOLBAR_ORDER_KEY).map(String::as_str), Some("ToolbarLog,ToolbarLock"));
        assert_eq!(reg.ui.get("ToolbarLock").map(String::as_str), Some("False"));
        assert!(app.db.get_setting(TOOLBAR_ORDER_KEY).is_none(), "nicht in der Datenbank");
        let req = crate::app::NewDb {
            name: "B".into(),
            path: dir.join("b.rdpdb"),
            user: "admin".into(),
            display: "Admin".into(),
            password: "pw-test-1".into(),
            keyfile: None,
            create_keyfile: false,
            overwrite: false,
            remember: false,
        };
        app.create_db(&req).unwrap();
        assert_eq!(app.db_reg.active, 1);
        let order = toolbar_order(&app);
        let at = |k: &str| order.iter().position(|x| *x == k).unwrap();
        assert!(order[0] == "ToolbarLog" && at("ToolbarLog") < at("ToolbarLock") && at("ToolbarLock") < at("ToolbarNewConnection"), "Reihenfolge gilt weiter: {order:?}");
        assert!(!app.cfg_bool("ToolbarLock"), "Schalter gilt weiter");
        // Umstieg: B trägt noch einen eigenen Wert, die Liste kennt den Schlüssel nicht, das Konto
        // hat noch keine Ansicht
        app.switch_db(0).unwrap();
        let b = &app.parked.get(&1).unwrap().0;
        b.set_setting("ToolbarSrvLog", "False");
        b.file().unwrap().update_prefs(&mut |p| {
            p.view = None;
            true
        }).unwrap();
        app.db_reg.ui.remove("ToolbarSrvLog");
        app.switch_db(1).unwrap();
        assert!(!app.cfg_bool("ToolbarSrvLog"));
        assert_eq!(crate::dbreg::Registry::load(&dir).ui.get("ToolbarSrvLog").map(String::as_str), Some("False"), "übernommen");
        assert_eq!(app.db.file().unwrap().own_prefs().view.and_then(|v| v.get("ToolbarSrvLog").cloned()).as_deref(), Some("False"), "ins Konto von B");
        // A hat ihre eigene Ansicht im Konto
        app.switch_db(0).unwrap();
        assert!(app.cfg_bool("ToolbarSrvLog"), "Konto von A");
        assert_eq!(crate::dbreg::Registry::load(&dir).ui.get("ToolbarSrvLog").map(String::as_str), Some("True"), "gespiegelt");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Mittelpunkt eines Bedienelements samt Dialogen (über accesskit).
    fn center_with_dialogs(app: &mut App, label: &str) -> Option<egui::Pos2> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            super::ui(app, ui);
            app.run_dialogs(ui.ctx());
        });
        out.textures_delta.clear();
        let upd = out.platform_output.accesskit_update?;
        upd.nodes.iter().filter(|(_, n)| n.label() == Some(label) && n.role() != egui::Role::Toolbar).filter_map(|(_, n)| n.bounds()).find(|b| b.x1 - b.x0 > 1.0).map(|b| pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32))
    }

    /// Klick auf ein Bedienelement samt Dialogen.
    fn click_with_dialogs(app: &mut App, label: &str) {
        let p = center_with_dialogs(app, label).unwrap_or_else(|| panic!("{label}"));
        for ev in [
            egui::Event::PointerMoved(p),
            egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
        ] {
            frame_with_dialogs(app, vec![ev]);
        }
    }

    /// Dialog "Toolbar anpassen ...": geöffnet über Ansicht und das Kontextmenü der Leiste.
    /// Abbrechen schreibt nichts, OK schreibt Reihenfolge und Haken.
    #[test]
    fn toolbar_dialog_ok_and_cancel() {
        let (mut app, dir, _g) = app_in("toolbar-dialog");
        let entry = t("Toolbar anpassen ...", "Customize toolbar ...");
        // Freie Fläche rechts für das Kontextmenü
        app.set_cfg_bool("ToolbarQuickConnect", false);
        app.set_cfg_bool("ToolbarUsers", false);
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        // Menü Ansicht
        click_with_dialogs(&mut app, t("Ansicht", "View"));
        click_with_dialogs(&mut app, "Toolbar");
        click_with_dialogs(&mut app, entry);
        assert_eq!(dialog_count(&app), 1, "Dialog aus Ansicht");
        for _ in 0..2 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        // Zeilen mit Haken untereinander, in der Reihenfolge der Leiste
        let mut rows = {
            let ctx = app.ctx.clone();
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                super::ui(&mut app, ui);
                app.run_dialogs(ui.ctx());
            });
            out.textures_delta.clear();
            let upd = out.platform_output.accesskit_update.expect("accesskit");
            let mut rows: Vec<(f64, f64, String)> = upd.nodes.iter().filter(|(_, n)| n.role() == egui::Role::CheckBox).filter_map(|(_, n)| Some((n.bounds()?.y0, n.bounds()?.x0, n.label()?.to_string()))).collect();
            rows.sort_by(|a, b| a.0.total_cmp(&b.0));
            rows
        };
        assert_eq!(rows.pop().map(|r| r.2).as_deref(), Some(toolbar::labels_label()), "darunter die Beschriftung");
        let want: Vec<&str> = TOOLBAR_KEYS.iter().map(|k| toolbar_item(k).1).collect();
        assert_eq!(rows.iter().map(|r| r.2.as_str()).collect::<Vec<_>>(), want, "{rows:?}");
        assert!(rows.windows(2).all(|w| w[0].1 == w[1].1 && w[1].0 >= w[0].0 + 20.0), "untereinander: {rows:?}");
        click_with_dialogs(&mut app, t("Nach unten", "Move down"));
        click_with_dialogs(&mut app, t("Abbrechen", "Cancel"));
        assert_eq!(dialog_count(&app), 0, "Abbrechen schließt");
        assert_eq!(app.cfg_str(TOOLBAR_ORDER_KEY), "", "Abbrechen schreibt nichts");
        assert!(!crate::dbreg::Registry::load(&dir).ui.contains_key(TOOLBAR_ORDER_KEY));

        // Kontextmenü der Leiste: Rechtsklick auf die freie Fläche
        let free = pos2(1195.0, center_of(&mut app, t("Sperren", "Lock")).expect("Knopf Sperren").y);
        frame_with_dialogs(&mut app, vec![egui::Event::PointerMoved(free)]);
        frame_with_dialogs(&mut app, vec![egui::Event::PointerButton { pos: free, button: egui::PointerButton::Secondary, pressed: true, modifiers: egui::Modifiers::NONE }]);
        frame_with_dialogs(&mut app, vec![egui::Event::PointerButton { pos: free, button: egui::PointerButton::Secondary, pressed: false, modifiers: egui::Modifiers::NONE }]);
        frame_with_dialogs(&mut app, Vec::new());
        click_with_dialogs(&mut app, entry);
        assert_eq!(dialog_count(&app), 1, "Dialog aus dem Kontextmenü");
        for _ in 0..2 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        click_with_dialogs(&mut app, t("Nach unten", "Move down"));
        click_with_dialogs(&mut app, "OK");
        assert_eq!(dialog_count(&app), 0, "OK schließt");
        // Standardreihenfolge mit Suche eins nach unten
        let mut want: Vec<&str> = TOOLBAR_KEYS.to_vec();
        want.swap(0, 1);
        let want = want.join(",");
        assert_eq!(app.cfg_str(TOOLBAR_ORDER_KEY), want);
        assert_eq!(crate::dbreg::Registry::load(&dir).ui.get(TOOLBAR_ORDER_KEY), Some(&want), "in databases.json");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ansicht > Toolbar: Beschriftung aus macht die Knöpfe schmaler, Groß höher, die Namen der Knöpfe
    /// bleiben für Bildschirmleser. Beides wandert mit dem Konto.
    #[test]
    fn toolbar_size_and_labels() {
        let (mut app, dir, _g) = app_in("toolbar-size");
        let label = t("Sperren", "Lock");
        let bounds = |app: &mut App| {
            for _ in 0..3 {
                frame_with_dialogs(app, Vec::new());
            }
            bounds_with_label(app, label).into_iter().find(|r| r.top() < 120.0).expect("Knopf Sperren")
        };
        let before = bounds(&mut app);
        for entry in [toolbar::labels_label(), toolbar::Size::Large.name()] {
            click_with_dialogs(&mut app, t("Ansicht", "View"));
            click_with_dialogs(&mut app, "Toolbar");
            click_with_dialogs(&mut app, entry);
        }
        assert_eq!(toolbar_style(&app), toolbar::Style { size: toolbar::Size::Large, labels: false });
        let after = bounds(&mut app);
        assert!(after.width() < before.width() && after.height() > before.height(), "{before:?} {after:?}");
        for k in [TOOLBAR_LABELS_KEY, TOOLBAR_SIZE_KEY] {
            assert!(crate::dbreg::ACCOUNT_VIEW_KEYS.contains(&k), "{k}");
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Der Bereich Erreichbarkeit der Übersicht bleibt stehen und wandert nicht Bild für Bild nach oben.
    #[test]
    fn overview_ping_panel_stays_put() {
        let (mut app, dir, _g) = app_in("overview");
        app.open_tab(Box::new(crate::tabs::overview::OverviewTab::default()));
        let label = t("Erreichbarkeit", "Reachability");
        let first = center_of(&mut app, label).expect("Überschrift Erreichbarkeit").y;
        let mut last = first;
        for _ in 0..40 {
            frame(&mut app, Vec::new());
            last = center_of(&mut app, label).expect("Überschrift Erreichbarkeit").y;
        }
        assert!((last - first).abs() < 0.5, "wandert von {first} nach {last}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Menü in der Titelleiste: die Menüs gehen wie sonst auf, daneben ist frei zum Ziehen, die
    /// Fensterknöpfe stehen im Zugriffsbaum, und die Zeile spart die Höhe der Menüzeile nicht am Baum.
    #[test]
    fn menu_in_title_bar() {
        let (mut app, dir, _g) = app_in("titlebar");
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let at = |app: &mut App, de, en| center_of(app, t(de, en));
        let edge = 1200.0 - 3.0 * 46.0;
        for (de, en) in [("Datei", "File"), ("Ansicht", "View"), ("Hilfe", "Help")] {
            let p = at(&mut app, de, en).expect(de);
            assert!(p.x < 800.0 && p.y < HEIGHT, "{de}: {p:?}");
        }
        for (de, en) in [("Minimieren", "Minimize"), ("Maximieren", "Maximize"), ("Fenster schließen", "Close window")] {
            let p = at(&mut app, de, en).expect(de);
            assert!(p.x > edge && p.y < HEIGHT, "{de}: {p:?}");
        }
        let ansicht = at(&mut app, "Ansicht", "View").unwrap();
        click_at(&mut app, ansicht);
        assert!(at(&mut app, "Menü in der Titelleiste", "Menu in the title bar").is_some_and(|p| p.y > HEIGHT), "Menü offen");
        assert!(app.session_cutouts().iter().all(|r| r.top() > 10.0), "liegt unter der Zeile");
        app.set_cfg_bool(crate::app::TITLE_KEY, false);
        frame(&mut app, Vec::new());
        assert!(at(&mut app, "Maximieren", "Maximize").is_none(), "gewöhnliche Titelleiste");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Schloss neben den Fensterknöpfen: ein Klick sperrt die Größe des Fensters, der nächste gibt sie frei.
    /// Ohne gemeinsame Titelleiste steht es rechts in der Menüzeile.
    #[test]
    fn window_size_lock() {
        let (mut app, dir, _g) = app_in("size-lock");
        assert!(!app.cfg_bool(crate::app::LOCK_SIZE_KEY), "ab Werk offen");
        let label = t("Fenstergröße sperren", "Lock window size");
        for merged in [true, false] {
            app.set_cfg_bool(crate::app::TITLE_KEY, merged);
            for _ in 0..3 {
                frame(&mut app, Vec::new());
            }
            let edge = if merged { 1200.0 - 3.0 * 46.0 } else { 1200.0 };
            for want in [true, false] {
                let p = center_of(&mut app, label).expect("Schloss");
                assert!(p.y < HEIGHT && p.x < edge && p.x > edge - 30.0, "eine Zeile {merged}: {p:?}");
                click_at(&mut app, p);
                assert_eq!(app.cfg_bool(crate::app::LOCK_SIZE_KEY), want);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Das Schloss hält auch die Breite des Baums: der Trenner lässt sich nur offen ziehen.
    #[test]
    fn window_size_lock_holds_the_tree() {
        let (mut app, dir, _g) = app_in("size-lock-tree");
        let drag = |app: &mut App, by: f32| {
            for _ in 0..3 {
                frame(app, Vec::new());
            }
            let from = egui::pos2(app.tree_width - 1.0, 400.0);
            let to = from + vec2(by, 0.0);
            let press = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            for events in [vec![egui::Event::PointerMoved(from)], vec![press(from, true)], vec![egui::Event::PointerMoved(from + vec2(by / 2.0, 0.0))], vec![egui::Event::PointerMoved(to)], vec![press(to, false)], Vec::new()] {
                frame(app, events);
            }
            app.tree_width
        };
        frame(&mut app, Vec::new());
        let start = app.tree_width;
        let wide = drag(&mut app, 60.0);
        assert!((wide - start - 60.0).abs() < 4.0, "offen: {start} -> {wide}");
        app.set_cfg_bool(crate::app::LOCK_SIZE_KEY, true);
        assert_eq!(drag(&mut app, 60.0), wide, "gesperrt");
        assert_eq!(drag(&mut app, -60.0), wide, "gesperrt");
        app.set_cfg_bool(crate::app::LOCK_SIZE_KEY, false);
        let narrow = drag(&mut app, -60.0);
        assert!((wide - narrow - 60.0).abs() < 4.0, "wieder offen: {wide} -> {narrow}");
        // Auch der Pin zum Ausblenden ruht, ob der Baum gerade steht oder nur aufgeklappt ist
        for (from, to) in [("DockLeft", "DockLeftAutoHide"), ("DockLeftAutoHide", "DockLeft")] {
            for locked in [true, false] {
                app.set_cfg_bool(crate::app::LOCK_SIZE_KEY, locked);
                // Eingeklappt: erst über den Streifen am Rand, sonst klappt der Baum gleich wieder zu
                app.tree_peek = true;
                for _ in 0..2 {
                    frame(&mut app, vec![egui::Event::PointerMoved(egui::pos2(10.0, 400.0))]);
                }
                let pin = center_of(&mut app, t("Automatisch ausblenden", "Auto hide")).expect("Pin");
                click_at(&mut app, pin);
                assert_eq!(app.cfg_str("ConnectionTreeState"), if locked { from } else { to }, "gesperrt {locked}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Menü Optionen: Plugins als Untermenü, ganz unten die Einstellungen der Datenbank und des Programms.
    #[test]
    fn options_menu_order() {
        let (mut app, dir, _g) = app_in("options-menu");
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let menu = center_of(&mut app, "Optionen").expect("Menü Optionen");
        click_at(&mut app, menu);
        let below = |app: &mut App, l: &str| bounds_with_label(app, l).into_iter().map(|r| r.center()).find(|c| c.y > menu.y + 20.0 && (c.x - menu.x).abs() < 300.0);
        let mut last = menu.y;
        for (l, _) in super::options_menu_labels(&app) {
            let p = below(&mut app, &l).unwrap_or_else(|| panic!("{l} fehlt"));
            assert!(p.y > last, "{l}: Reihenfolge wie in options_menu_labels");
            last = p.y;
        }
        for (menu, item) in [("Plugins", "Active Directory Import"), ("Plugins", "Plugins verwalten...")] {
            let p = below(&mut app, menu).unwrap();
            for _ in 0..6 {
                frame(&mut app, vec![egui::Event::PointerMoved(p)]);
            }
            assert!(center_of(&mut app, item).is_some_and(|c| c.x > p.x), "{menu} > {item}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nur ein Menüknopf: dahinter stehen alle Menüs, der Schalter darin holt die Menüzeile zurück.
    #[test]
    fn single_menu_button() {
        let (mut app, dir, _g) = app_in("single-menu");
        assert!(!app.cfg_bool(crate::app::SINGLE_MENU_KEY), "ab Werk aus");
        app.set_cfg_bool(crate::app::SINGLE_MENU_KEY, true);
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        assert!(center_of(&mut app, t("Ansicht", "View")).is_none(), "nur der Knopf");
        let button = center_of(&mut app, t("Menü", "Menu")).expect("Menüknopf");
        assert!(button.y < HEIGHT && button.x < 80.0, "{button:?}");
        click_at(&mut app, button);
        let mut last = HEIGHT;
        for (de, en) in [("Datei", "File"), ("Bearbeiten", "Edit"), ("Anzeigen", "Show"), ("Ansicht", "View"), ("Optionen", "Options"), ("Sicherheit", "Security"), ("Hilfe", "Help")] {
            let p = center_of(&mut app, t(de, en)).expect(de);
            assert!(p.y > last, "{de} untereinander: {p:?}");
            last = p.y;
        }
        let view = center_of(&mut app, t("Ansicht", "View")).unwrap();
        for _ in 0..6 {
            frame(&mut app, vec![egui::Event::PointerMoved(view)]);
        }
        let switch = center_of(&mut app, frameject::menu::single_label()).expect("Schalter");
        click_at(&mut app, switch);
        assert!(!app.cfg_bool(crate::app::SINGLE_MENU_KEY));
        frame(&mut app, Vec::new());
        assert!(center_of(&mut app, t("Ansicht", "View")).is_some_and(|p| p.y < HEIGHT), "Menüzeile wieder da");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ist ein Menü der Leiste offen, öffnet Überfahren eines anderen Menüs dieses, nach links wie
    /// nach rechts.
    #[test]
    fn menu_bar_hover_switches_both_ways() {
        let (mut app, dir, _g) = app_in("menubar");
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let ansicht = center_of(&mut app, t("Ansicht", "View")).expect("Menü Ansicht");
        let security = center_of(&mut app, t("Sicherheit", "Security")).expect("Menü Sicherheit");
        let hilfe = center_of(&mut app, t("Hilfe", "Help")).expect("Menü Hilfe");
        let design = "Themes";
        let hover = |app: &mut App, p: egui::Pos2| {
            for _ in 0..3 {
                frame(app, vec![egui::Event::PointerMoved(p)]);
            }
        };
        // Datei -> Anzeigen (rechts)
        let datei = center_of(&mut app, t("Datei", "File")).expect("Menü Datei");
        let anzeigen = center_of(&mut app, t("Anzeigen", "Show")).expect("Menü Anzeigen");
        click_at(&mut app, datei);
        assert!(center_of(&mut app, t("Schließen", "Close")).is_some(), "Datei offen");
        hover(&mut app, anzeigen);
        assert!(center_of(&mut app, t("Sitzungen", "Sessions")).is_some(), "Datei nach rechts: Anzeigen offen");
        assert!(center_of(&mut app, "Verbindungscheck").or_else(|| center_of(&mut app, "Connection check")).is_some());
        // Logbuch und Serverlog stehen hier, nicht unter Optionen
        // (derselbe Text steht auch in der Toolbar, die weiter oben liegt)
        let below = |app: &mut App, l: &str| bounds_with_label(app, l).into_iter().find(|r| r.top() > anzeigen.y + 40.0);
        assert!(below(&mut app, "Serverlog").is_some());
        let options = center_of(&mut app, t("Optionen", "Options")).expect("Menü Optionen");
        hover(&mut app, options);
        assert!(center_of(&mut app, t("Tastenfolgen", "Key sequences")).is_some(), "Optionen offen");
        assert!(below(&mut app, "Serverlog").is_none(), "nicht unter Optionen");
        frame(&mut app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        frame(&mut app, Vec::new());
        click_at(&mut app, ansicht);
        assert!(center_of(&mut app, design).is_some(), "Ansicht offen");
        hover(&mut app, security);
        assert!(center_of(&mut app, t("Eigenes Kennwort ändern…", "Change own password…")).is_some(), "nach rechts: Sicherheit offen");
        hover(&mut app, ansicht);
        assert!(center_of(&mut app, design).is_some(), "nach links: Ansicht offen");
        hover(&mut app, hilfe);
        assert!(center_of(&mut app, t("Kurzanleitung", "Quick guide")).is_some(), "nach rechts: Hilfe offen");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ansicht > Themes, Schriftart, Schriftgröße: ein Klick gilt sofort und steht in den Einstellungen.
    #[test]
    fn view_menu_picks_look_and_font() {
        let (mut app, dir, _g) = app_in("design-menu");
        crate::theme::install_fonts(&app.ctx.clone(), "");
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let pick = |app: &mut App, menu: &str, entry: &str| {
            let p = center_of(app, t("Ansicht", "View")).expect("Menü Ansicht");
            click_at(app, p);
            let p = center_of(app, menu).expect(menu);
            for _ in 0..4 {
                frame(app, vec![egui::Event::PointerMoved(p)]);
            }
            let p = center_of(app, entry).unwrap_or_else(|| panic!("{entry} fehlt"));
            click_at(app, p);
            for _ in 0..2 {
                frame(app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
                frame(app, Vec::new());
            }
        };
        assert_eq!((app.look.id(), app.look.gloss), (crate::theme::STANDARD_LIGHT, true), "ab Werk");
        pick(&mut app, "Themes", "Fjord");
        assert_eq!((app.look.id(), app.pal.dark), ("fjord", true));
        assert_eq!((app.cfg_str("Design"), app.cfg_str("Look")), ("Dark".into(), "kiesel fjord".into()));
        pick(&mut app, "Themes", view::gloss_label());
        assert_eq!((app.look.gloss, app.pal.gloss, app.cfg_str("Gloss")), (false, false, "False".into()));
        pick(&mut app, t("Schriftart", "Font"), "Tahoma");
        assert_eq!((app.cfg_str("UiFont").as_str(), app.ui_font.as_str()), ("Tahoma", "Tahoma"));
        pick(&mut app, t("Schriftgröße", "Font size"), view::size_name(125));
        assert_eq!((app.cfg_str("TextSize").as_str(), app.text_size), ("125", 125));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Was bis 1.7 gespeichert wurde, gilt weiter: alte Kennungen, "Dunkel" aus alten Datenbanken.
    #[test]
    fn saved_looks_from_before_still_count() {
        let look = |design: &str, look: &str| crate::app::choice(|k| match k { "Design" => design, "Look" => look, _ => "" }.to_string());
        assert_eq!(look("ProfessionalSystem", "").id(), crate::theme::STANDARD_LIGHT);
        assert_eq!(look("Dark", "pro-medium").id(), crate::theme::STANDARD_DARK);
        assert_eq!(look("Dunkel", crate::theme::CLASSIC).id(), crate::theme::CLASSIC);
        assert!(look("Dunkel", "").palette().dark);
        assert_eq!(look("Dark", "coral-medium").id(), "abendrot");
        assert_eq!(look("Light", "nord").id(), "fjord", "gab es nur dunkel");
        assert!(look("", "").gloss);
    }

    /// Auswahl der Baumgröße: Standard ist die Größe ohne Einstellung, eine früher eingestellte
    /// Zwischengröße steht mit dabei.
    #[test]
    fn tree_sizes_keep_odd_value() {
        assert!((tree_font_px("9") - tree_font_px("")).abs() < 0.01);
        assert_eq!(tree_font_px("unsinn"), tree_font_px(""));
        let values = |cur: &str| tree_sizes(cur).into_iter().map(|(_, v)| v).collect::<Vec<_>>();
        assert_eq!(values(""), ["8", "", "10", "11", "12", "14", "16"]);
        assert_eq!(values("9"), values(""));
        assert_eq!(values("9.5"), ["8", "", "9.5", "10", "11", "12", "14", "16"]);
    }

    /// Der Baum nimmt die Schrift des Programms, auch wenn aus einer früheren Fassung noch eine
    /// eigene eingestellt ist; die Zeilen wachsen mit der Größe, ohne Einstellung 16 Pixel.
    #[test]
    fn tree_follows_ui_font() {
        let (mut app, dir, _g) = app_in("rdpm-tree-font");
        crate::theme::install_fonts(&app.ctx.clone(), "");
        app.save_conn(Connection::new(ROOT_FOLDER, Protocol::Rdp));
        app.set_cfg("TreeFontName", "Arial");
        let look = |app: &mut App| {
            for _ in 0..2 {
                frame(app, Vec::new());
            }
            let ctx = app.ctx.clone();
            let mut got = (FontId::default(), 0.0, 0.0);
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                let f = tree_font(app, false);
                let w = ui.painter().layout_no_wrap("Verbindungen".into(), f.clone(), Color32::WHITE).size().x;
                got = (f.clone(), tree_row_h(ui.ctx(), &f), w);
            }).textures_delta.clear();
            got
        };
        let jost = look(&mut app);
        assert_eq!((jost.0.clone(), jost.1), (FontId::proportional(12.0), ROW_H));
        app.set_cfg("UiFont", "Segoe UI");
        let segoe = look(&mut app);
        assert!(segoe.1 == ROW_H && segoe.2 != jost.2, "{jost:?} {segoe:?}");
        app.set_cfg("TreeFont", "18");
        let big = look(&mut app);
        assert_eq!(big.0, FontId::proportional(24.0));
        assert!((24.0..=41.0).contains(&big.1), "{big:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Enter im Feld des Sperrbildschirms entsperrt wie der Knopf und löscht die Sperre in
    /// `databases.json`. Der Sperrbildschirm bietet weder eine andere Datenbank noch Merken an,
    /// ohne Schlüsseldatei am Konto auch kein Feld dafür.
    #[test]
    fn enter_unlocks_lock_screen() {
        let (mut app, dir, _g) = app_in("enter-lock");
        app.lock();
        app.lock_input = crate::testutil::PASSWORD.into();
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        assert!(app.locked && crate::dbreg::Registry::load(&dir).locked.is_some());
        assert!(center_of(&mut app, t("Entsperren", "Unlock")).is_some(), "Sperrbildschirm");
        assert!(center_of(&mut app, t("Beenden", "Exit")).is_some(), "Beenden auch gesperrt");
        for label in [t("Andere Datenbank", "Other database"), t("Auf diesem PC merken", "Remember on this PC"), t("Schlüsseldatei", "Key file")] {
            assert!(center_of(&mut app, label).is_none(), "kein {label}");
        }
        frame(&mut app, vec![enter()]);
        assert!(!app.locked, "Enter entsperrt");
        assert!(crate::dbreg::Registry::load(&dir).locked.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Gesperrt beendet: die Anmeldung beim Start (die gesperrte Datenbank ist nicht offen) bietet
    /// "Andere Datenbank" an, damit die Sperre kein Gefängnis wird.
    #[test]
    fn locked_start_login_offers_other_db() {
        let (mut app, dir, _g) = app_in("locked-start");
        app.lock();
        drop(app);
        let mut app = App::new(&egui::Context::default(), None);
        assert!(app.login.is_some() && app.db_reg.locked.is_some());
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        assert!(center_of(&mut app, t("Andere Datenbank", "Other database")).is_some());
        assert!(center_of(&mut app, t("Beenden", "Exit")).is_some(), "Beenden auf der Anmeldung");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Konto mit Schlüsseldatei: der Sperrbildschirm zeigt das Feld, vorbelegt aus der Liste;
    /// Kennwort und Enter genügen dann.
    #[test]
    fn lock_screen_asks_for_keyfile() {
        let (mut app, dir, _g) = app_in("lock-keyfile");
        let key = dir.join("admin.key");
        let req = crate::app::NewDb {
            name: "IT".into(),
            path: dir.join("kf.rdpdb"),
            user: "admin".into(),
            display: "Admin".into(),
            password: "pw-test-1".into(),
            keyfile: Some(key.clone()),
            create_keyfile: true,
            overwrite: false,
            remember: true,
        };
        app.create_db(&req).unwrap();
        app.lock();
        assert_eq!(app.lock_keyfile, app.db_reg.list[app.db_reg.active].keyfile);
        app.lock_input = "pw-test-1".into();
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        assert!(center_of(&mut app, t("Schlüsseldatei", "Key file")).is_some(), "Feld für die Schlüsseldatei");
        assert!(center_of(&mut app, t("Auf diesem PC merken", "Remember on this PC")).is_none());
        frame(&mut app, vec![enter()]);
        assert!(!app.locked, "Enter entsperrt: {:?}", app.lock_error);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Beschriftungen aller Bedienelemente eines Bilds (über accesskit).
    fn all_labels(app: &mut App) -> Vec<String> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| super::ui(app, ui));
        out.textures_delta.clear();
        let Some(upd) = out.platform_output.accesskit_update else { return Vec::new() };
        upd.nodes.iter().flat_map(|(_, n)| [n.label().map(String::from), n.value().map(String::from)]).flatten().collect()
    }

    /// Ausgegraut? `None`, wenn es kein sichtbares Element mit der Beschriftung gibt.
    fn disabled(app: &mut App, label: &str) -> Option<bool> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| super::ui(app, ui));
        out.textures_delta.clear();
        let upd = out.platform_output.accesskit_update?;
        upd.nodes.iter().filter(|(_, n)| n.label() == Some(label)).find(|(_, n)| n.bounds().is_some_and(|b| b.x1 - b.x0 > 1.0)).map(|(_, n)| n.is_disabled())
    }

    fn key(k: egui::Key, m: egui::Modifiers) -> egui::Event {
        egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: m }
    }

    /// Verbindung "Server1" im aufgeklappten Wurzelordner, ihre Kennung.
    fn add_server(app: &mut App) -> String {
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "Server1".into();
        c.target = "srv1".into();
        let id = c.id.clone();
        app.save_conn(c);
        if let Some(f) = app.folder_mut(ROOT_FOLDER) {
            f.expanded = true;
        }
        id
    }

    /// Offene und gerade geöffnete Dialoge (die übernimmt erst `run_dialogs`).
    fn dialog_count(app: &App) -> usize {
        app.dialogs.len() + app.new_dialogs.len()
    }

    fn clear_dialogs(app: &mut App) {
        app.dialogs.clear();
        app.new_dialogs.clear();
    }

    fn live_conns(app: &App) -> usize {
        app.conns.iter().filter(|c| !c.deleted).count()
    }

    /// Datei > Wiederherstellen: mit offener Datenbank und ohne Datenbank bedienbar (eine Sicherung
    /// lässt sich dann als eigene Datenbank aufnehmen), während einer Anmeldung und auf dem
    /// Sperrbildschirm nicht. Backup braucht immer eine offene Datenbank.
    #[test]
    fn restore_menu_without_db() {
        let (mut app, dir, _g) = app_in("restore-menu");
        let (restore, datei) = (t("Wiederherstellen", "Restore"), t("Datei", "File"));
        let state = |app: &mut App| {
            for _ in 0..3 {
                frame(app, Vec::new());
            }
            let p = center_of(app, datei).expect("Menü Datei");
            click_at(app, p);
            let r = (disabled(app, restore), disabled(app, "Backup"));
            frame(app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
            frame(app, Vec::new());
            r
        };
        assert_eq!(state(&mut app), (Some(false), Some(false)), "offene Datenbank");
        app.close_db();
        assert!(app.no_db());
        assert_eq!(state(&mut app), (Some(false), Some(true)), "ohne Datenbank");
        app.switch_db(0).unwrap();
        assert!(app.login.is_some());
        assert_eq!(state(&mut app), (Some(true), Some(true)), "während der Anmeldung");
        crate::testutil::login(&mut app);
        app.lock();
        assert_eq!(state(&mut app), (Some(true), Some(true)), "gesperrt");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Menü Datei in der Reihenfolge, die der Benutzer vorgegeben hat (Untermenüs ausgenommen).
    #[test]
    fn file_menu_labels_match_spec() {
        let (app, dir, _g) = app_in("file-labels");
        let got: Vec<String> = file_menu_labels(&app).into_iter().map(|(l, _)| l).collect();
        let want = [
            "Neue Datenbank ...",
            "Datenbank öffnen ...",
            "Datenbank auf Server öffnen ...",
            "Zuletzt verwendet",
            "Schließen",
            "Datenbankliste",
            "Aus Liste entfernen",
            "Auf Server umziehen ...",
            "Backup",
            "Wiederherstellen",
            "Aus früherem Stand zurückholen ...",
            "Sperren",
            "Beenden",
        ];
        assert_eq!(got, want);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// "Benutzerverwaltung" gibt es nur für Administratoren: für Bearbeiter und Leser ist der
    /// Eintrag ausgegraut und der Einstieg (auch `REMOTEJECT_DIALOG=users`) öffnet nichts; die beiden
    /// Schlüssel-Einträge der Administratoren fehlen ganz. "Anmeldung absichern" bleibt für alle.
    #[test]
    fn users_dialog_only_for_admin() {
        let (mut app, dir, _g) = app_in("konten-admin");
        let (file, kek) = (app.db.file().unwrap().path().to_path_buf(), app.kek.clone().unwrap());
        // Rolle mit signiertem Protokolleintrag, sonst gälte beim Öffnen nur Leser
        let set_role = |role: crate::dbfile::file::Role| crate::dbfile::file::DbFile::open_with_kek(&file, crate::testutil::USER, &kek).unwrap().force_own_role(role);
        for role in ["editor", "reader"] {
            app.release_db();
            set_role(crate::dbfile::file::Role::from_code(role));
            app.reopen_db(&file, crate::testutil::USER, kek.clone()).unwrap();
            assert_eq!(app.db.file().unwrap().me().role.code(), role);
            clear_dialogs(&mut app);
            crate::dialogs::users::open_users(&mut app);
            assert_eq!(dialog_count(&app), 0, "{role}: öffnet nichts");
            // Der Weg von `REMOTEJECT_DIALOG=users` legt auch keine Beispielkonten an
            let before = app.db.file().unwrap().users().len();
            crate::dialogs::users::demo_users(&mut app);
            assert_eq!(dialog_count(&app), 0, "{role}: Foto-Weg öffnet nichts");
            assert_eq!(app.db.file().unwrap().users().len(), before);
            for _ in 0..3 {
                frame(&mut app, Vec::new());
            }
            let menu = center_of(&mut app, "Sicherheit").unwrap();
            click_at(&mut app, menu);
            assert_eq!(disabled(&mut app, "Benutzerverwaltung…"), Some(true), "{role}");
            assert_eq!(disabled(&mut app, "Datenbankschlüssel erneuern…"), None, "{role}: nicht im Menü");
            assert_eq!(disabled(&mut app, "Notfallschlüssel…"), None, "{role}: nicht im Menü");
            assert_eq!(disabled(&mut app, "Superadmin aktivieren…"), None, "{role}: nicht im Menü");
            assert_eq!(disabled(&mut app, "Anmeldung absichern…"), Some(false), "{role}");
            frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        }
        app.release_db();
        set_role(crate::dbfile::file::Role::Admin);
        app.reopen_db(&file, crate::testutil::USER, kek.clone()).unwrap();
        clear_dialogs(&mut app);
        crate::dialogs::users::open_users(&mut app);
        assert_eq!(dialog_count(&app), 1, "Administrator: Dialog offen");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Menü Sicherheit zwischen Optionen und Hilfe, ohne persönlichen Bereich mit genau neun
    /// Einträgen, für den Administrator (Gründungskonto, eigener Schlüssel) alle bedienbar außer
    /// "Superadmin aktivieren…", das ohne Notfallschlüssel ausgegraut ist. Mit gültigem Superadmin
    /// heißt es "Superadmin neu einrichten…". Ein Bearbeiter sieht die drei Schlüssel-Einträge der
    /// Administratoren nicht.
    #[test]
    fn accounts_menu_labels() {
        let (mut app, dir, _g) = app_in("konten-labels");
        assert_eq!(
            super::accounts_menu_labels(&app),
            [
                "Eigenes Kennwort ändern…",
                "Anmeldung absichern…",
                "Anmeldung merken",
                "Datenbankschlüssel erneuern…",
                "Notfallschlüssel…",
                "Superadmin aktivieren…",
                "Persönlichen Bereich anlegen",
                "Änderungsprotokoll",
                "Benutzerverwaltung…"
            ]
        );
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let menu = center_of(&mut app, "Sicherheit").unwrap();
        click_at(&mut app, menu);
        assert_eq!(disabled(&mut app, "Superadmin aktivieren…"), Some(true), "ohne Notfallschlüssel ausgegraut");
        frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        // Mit Notfallschlüssel bedienbar, mit gültigem Superadmin "neu einrichten"
        let escrow = crate::dbfile::escrow::new_escrow_file();
        app.db.file().unwrap().set_escrow(&escrow, None).unwrap();
        app.reload_all();
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let menu = center_of(&mut app, "Sicherheit").unwrap();
        click_at(&mut app, menu);
        assert_eq!(disabled(&mut app, "Superadmin aktivieren…"), Some(false));
        frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        app.db.file().unwrap().activate_superadmin(&escrow, "superadmin-kennwort-1", &[7u8; 32]).unwrap();
        app.reload_all();
        let labels = super::accounts_menu_labels(&app);
        assert_eq!(labels[5], "Superadmin neu einrichten…", "{labels:?}");
        assert!(!labels.contains(&"Superadmin aktivieren…"));
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let menu = center_of(&mut app, "Sicherheit").unwrap();
        click_at(&mut app, menu);
        assert_eq!(disabled(&mut app, "Superadmin neu einrichten…"), Some(false));
        frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let x = |app: &mut App, l: &str| center_of(app, l).unwrap_or_else(|| panic!("Menü {l}")).x;
        let (options, security, help) = (x(&mut app, "Optionen"), x(&mut app, "Sicherheit"), x(&mut app, "Hilfe"));
        assert!(options < security && security < help, "{options} {security} {help}");
        let menu = center_of(&mut app, "Sicherheit").unwrap();
        click_at(&mut app, menu);
        assert_eq!(disabled(&mut app, "Eigenes Kennwort ändern…"), Some(false));
        assert_eq!(disabled(&mut app, "Anmeldung absichern…"), Some(false));
        assert_eq!(disabled(&mut app, "Anmeldung merken"), Some(false));
        assert_eq!(disabled(&mut app, "Persönlichen Bereich anlegen"), Some(false));
        assert_eq!(disabled(&mut app, "Benutzerverwaltung…"), Some(false));
        assert_eq!(disabled(&mut app, "Datenbankschlüssel erneuern…"), Some(false));
        assert_eq!(disabled(&mut app, "Notfallschlüssel…"), Some(false));
        let item = center_of(&mut app, "Eigenes Kennwort ändern…").unwrap();
        click_at(&mut app, item);
        assert_eq!(dialog_count(&app), 1, "Dialog Kennwort ändern offen");
        // Ist der Superadmin selbst angemeldet, fehlt "neu einrichten" (sich selbst setzt er nicht zurück)
        let own = app.db.file().unwrap().me().id;
        let real = app.superadmin.clone();
        app.superadmin = Some(crate::dbfile::superadmin::SuperadminInfo { id: own, valid: true, gen: 1 });
        let labels = super::accounts_menu_labels(&app);
        assert!(!labels.iter().any(|l| l.starts_with("Superadmin")), "{labels:?}");
        assert!(labels.contains(&"Notfallschlüssel…"), "{labels:?}");
        app.superadmin = real;
        // Als Bearbeiter (Rolle mit signiertem Protokolleintrag)
        clear_dialogs(&mut app);
        let (file, kek) = (app.db.file().unwrap().path().to_path_buf(), app.kek.clone().unwrap());
        app.release_db();
        crate::dbfile::file::DbFile::open_with_kek(&file, crate::testutil::USER, &kek).unwrap().force_own_role(crate::dbfile::file::Role::Editor);
        app.reopen_db(&file, crate::testutil::USER, kek).unwrap();
        assert_eq!(super::accounts_menu_labels(&app), ["Eigenes Kennwort ändern…", "Anmeldung absichern…", "Anmeldung merken", "Persönlichen Bereich anlegen", "Änderungsprotokoll", "Benutzerverwaltung…"]);
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let menu = center_of(&mut app, "Sicherheit").unwrap();
        click_at(&mut app, menu);
        assert_eq!(disabled(&mut app, "Datenbankschlüssel erneuern…"), None);
        assert_eq!(disabled(&mut app, "Notfallschlüssel…"), None);
        assert_eq!(disabled(&mut app, "Superadmin neu einrichten…"), None);
        assert_eq!(disabled(&mut app, "Benutzerverwaltung…"), Some(true));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Haken eines Eintrags (Bildschirmleser-Baum): `None` ohne sichtbares Element, `Some(None)`
    /// ohne Haken-Angabe.
    fn toggled(app: &mut App, label: &str) -> Option<Option<bool>> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| super::ui(app, ui));
        out.textures_delta.clear();
        let upd = out.platform_output.accesskit_update?;
        upd.nodes
            .iter()
            .filter(|(_, n)| n.label() == Some(label))
            .find(|(_, n)| n.bounds().is_some_and(|b| b.x1 - b.x0 > 1.0))
            .map(|(_, n)| n.toggled().map(|t| t == egui::accesskit::Toggled::True))
    }

    /// Sicherheit > "Anmeldung merken": Haken folgt dem gemerkten Zustand, ein Klick schaltet um.
    /// Ohne angemeldete Datenbank ist das Menü Sicherheit ausgegraut.
    #[test]
    fn remember_toggle_in_accounts_menu() {
        let (mut app, dir, _g) = app_in("konten-merken");
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let menu = center_of(&mut app, "Sicherheit").unwrap();
        click_at(&mut app, menu);
        assert_eq!(disabled(&mut app, "Anmeldung merken"), Some(false));
        assert_eq!(toggled(&mut app, "Anmeldung merken"), Some(Some(false)));
        let item = center_of(&mut app, "Anmeldung merken").unwrap();
        click_at(&mut app, item);
        assert!(app.is_remembered(), "Klick merkt");
        frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        let menu = center_of(&mut app, "Sicherheit").unwrap();
        click_at(&mut app, menu);
        assert_eq!(toggled(&mut app, "Anmeldung merken"), Some(Some(true)));
        let item = center_of(&mut app, "Anmeldung merken").unwrap();
        click_at(&mut app, item);
        assert!(!app.is_remembered(), "zweiter Klick vergisst");
        frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        app.close_db();
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        assert!(!app.can_toggle_remember());
        assert_eq!(disabled(&mut app, "Sicherheit"), Some(true), "ohne Datenbank ausgegraut");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Erzwungener Kennwortwechsel: Esc schließt nicht, das Fenster dahinter nimmt keine Klicks,
    /// "Abmelden" schließt die Datenbank.
    #[test]
    fn forced_password_change_blocks_window() {
        let (mut app, dir, _g) = app_in("pflichtwechsel");
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        let file = center_with_dialogs(&mut app, "Datei").expect("Menü Datei");
        app.open_dialog(Box::new(crate::dialogs::accounts::ChangePwDlg::new(true)));
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        frame_with_dialogs(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert_eq!(dialog_count(&app), 1, "Esc schließt nicht");
        assert!(center_with_dialogs(&mut app, "Abmelden").is_some(), "Abmelden statt Abbrechen");
        assert!(center_with_dialogs(&mut app, "Abbrechen").is_none());
        // Tab wandert nur durch den Dialog, nie in die Menüleiste, Werkzeugleiste oder Suche
        // dahinter; Enter dort löst also nichts aus. Auch nicht, nachdem ein Klick daneben den
        // Fokus genommen hat.
        let dialog = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("changepw"));
        let tab_through = |app: &mut App| {
            let mut seen = 0;
            for _ in 0..12 {
                frame_with_dialogs(app, vec![key(egui::Key::Tab, egui::Modifiers::NONE)]);
                if let Some(focused) = app.ctx.memory(|m| m.focused()) {
                    assert_eq!(app.ctx.read_response(focused).map(|r| r.layer_id), Some(dialog), "Fokus hinter dem Dialog");
                    seen += 1;
                }
            }
            assert!(seen >= 10, "Tab bewegt den Fokus ({seen})");
        };
        tab_through(&mut app);
        for ev in [
            egui::Event::PointerMoved(file),
            egui::Event::PointerButton { pos: file, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            egui::Event::PointerButton { pos: file, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
        ] {
            frame_with_dialogs(&mut app, vec![ev]);
        }
        assert!(center_with_dialogs(&mut app, "Neue Datenbank ...").is_none(), "Menü Datei bleibt zu");
        tab_through(&mut app);
        assert!(center_with_dialogs(&mut app, "Neue Datenbank ...").is_none(), "kein Menü offen");
        assert!(app.db_ready() && dialog_count(&app) == 1);
        click_with_dialogs(&mut app, "Abmelden");
        assert!(app.no_db(), "Datenbank geschlossen");
        assert_eq!(dialog_count(&app), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Erzwungenes "Anmeldung absichern" (der Administrator verlangt OTP): Esc schließt nicht, es
    /// gibt kein Schließen-Kreuz, ein Klick dahinter öffnet kein Menü, Tab bleibt im Dialog,
    /// "Weiter" geht nicht, "Abmelden" schließt die Datenbank.
    #[test]
    fn forced_security_blocks_window() {
        let (mut app, dir, _g) = app_in("absichern-erzwungen");
        let (file, kek) = (app.db.file().unwrap().path().to_path_buf(), app.kek.clone().unwrap());
        app.release_db();
        rusqlite::Connection::open(&file).unwrap().execute("UPDATE users SET required=1", []).unwrap();
        app.reopen_db(&file, crate::testutil::USER, kek).unwrap();
        clear_dialogs(&mut app);
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        let file_menu = center_with_dialogs(&mut app, "Datei").expect("Menü Datei");
        app.enforce_factors(None);
        assert_eq!(dialog_count(&app), 1);
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        frame_with_dialogs(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert_eq!(dialog_count(&app), 1, "Esc schließt nicht");
        assert!(center_with_dialogs(&mut app, "Abmelden").is_some());
        assert!(center_with_dialogs(&mut app, "Schließen").is_none(), "kein Schließen-Kreuz");
        let dialog = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("security"));
        let tab_through = |app: &mut App| {
            let mut seen = 0;
            for _ in 0..12 {
                frame_with_dialogs(app, vec![key(egui::Key::Tab, egui::Modifiers::NONE)]);
                if let Some(focused) = app.ctx.memory(|m| m.focused()) {
                    assert_eq!(app.ctx.read_response(focused).map(|r| r.layer_id), Some(dialog), "Fokus hinter dem Dialog");
                    seen += 1;
                }
            }
            // Beim Umlauf am Ende der Ebene ist der Fokus kurz leer, nie aber dahinter
            assert!(seen >= 6, "Tab bewegt den Fokus ({seen})");
        };
        tab_through(&mut app);
        for ev in [
            egui::Event::PointerMoved(file_menu),
            egui::Event::PointerButton { pos: file_menu, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            egui::Event::PointerButton { pos: file_menu, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
        ] {
            frame_with_dialogs(&mut app, vec![ev]);
        }
        assert!(center_with_dialogs(&mut app, "Neue Datenbank ...").is_none(), "Menü Datei bleibt zu");
        tab_through(&mut app);
        click_with_dialogs(&mut app, "Weiter");
        assert!(app.db_ready() && dialog_count(&app) == 1, "Weiter geht erst mit OTP");
        click_with_dialogs(&mut app, "Abmelden");
        assert!(app.no_db(), "Datenbank geschlossen");
        assert_eq!(dialog_count(&app), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Klick über den Bildschirmleser (AccessKit) auf das sichtbare Element mit dieser Beschriftung,
    /// samt Dialogen. `false`, wenn es keines gibt.
    fn accesskit_click(app: &mut App, label: &str) -> bool {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            super::ui(app, ui);
            app.run_dialogs(ui.ctx());
        });
        out.textures_delta.clear();
        let Some(upd) = out.platform_output.accesskit_update else { return false };
        let Some(node) = upd.nodes.iter().find(|(_, n)| n.label() == Some(label) && n.bounds().is_some_and(|b| b.x1 - b.x0 > 1.0)).map(|(id, _)| *id) else { return false };
        let req = egui::accesskit::ActionRequest { action: egui::accesskit::Action::Click, target_tree: egui::accesskit::TreeId::ROOT, target_node: node, data: None };
        frame_with_dialogs(app, vec![egui::Event::AccessKitActionRequest(req)]);
        frame_with_dialogs(app, Vec::new());
        true
    }

    /// Erzwungenes "Anmeldung absichern": die modale Ebene hält Maus und Tasten ab, Klicks über
    /// den Bildschirmleser aber nicht. Menüleiste, Werkzeugleiste und Baum sind deshalb
    /// ausgegraut und nehmen auch solche Klicks nicht an.
    #[test]
    fn setup_pending_refuses_accesskit_clicks() {
        let (mut app, dir, _g) = app_in("absichern-accesskit");
        app.set_cfg_bool("MainToolbar", true);
        app.set_cfg_bool("ShowToolbar", true);
        add_server(&mut app);
        let (file, kek) = (app.db.file().unwrap().path().to_path_buf(), app.kek.clone().unwrap());
        app.release_db();
        rusqlite::Connection::open(&file).unwrap().execute("UPDATE users SET required=1", []).unwrap();
        app.reopen_db(&file, crate::testutil::USER, kek).unwrap();
        clear_dialogs(&mut app);
        if let Some(f) = app.folder_mut(ROOT_FOLDER) {
            f.expanded = true;
        }
        app.enforce_factors(None);
        assert!(app.setup_pending() && dialog_count(&app) == 1);
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        assert!(accesskit_click(&mut app, "Neue Verbindung"), "Knopf der Werkzeugleiste sichtbar");
        assert_eq!(dialog_count(&app), 1, "kein Dialog Neue Verbindung");
        assert!(accesskit_click(&mut app, "Datei"));
        assert!(center_with_dialogs(&mut app, "Neue Datenbank ...").is_none(), "Menü Datei bleibt zu");
        app.selected = None;
        assert!(accesskit_click(&mut app, "Server1"), "Baum sichtbar");
        assert!(app.selected.is_none(), "Baum nimmt keinen Klick");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nicht erzwungen schließt Esc den Dialog.
    #[test]
    fn password_change_closes_on_escape() {
        let (mut app, dir, _g) = app_in("kennwort-esc");
        app.open_dialog(Box::new(crate::dialogs::accounts::ChangePwDlg::new(false)));
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        assert!(center_with_dialogs(&mut app, "Abbrechen").is_some());
        frame_with_dialogs(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert_eq!(dialog_count(&app), 0);
        assert!(app.db_ready());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Anmeldung, die nur noch den OTP-Code braucht (gemerkter Schlüssel): nur das OTP-Feld ist
    /// bedienbar und hat den Fokus, Enter darin meldet an.
    #[test]
    fn login_only_otp_field() {
        let (mut app, dir, _g) = app_in("nur-otp");
        let i = app.db_reg.add(&dir.join("fehlt.rdpdb"), "IT", "admin", "", &dir);
        app.login = Some(crate::app::LoginState {
            index: i,
            user: "admin".into(),
            need_otp: true,
            focus_otp: true,
            kek: Some(crate::dbfile::crypto::SecretKey::random()),
            error: Some("Bitte den OTP-Code eingeben.".into()),
            ..Default::default()
        });
        app.locked = true;
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        // Konto, Kennwort, Schlüsseldatei und OTP-Code; bedienbar nur das letzte
        let inputs = text_inputs(&mut app);
        assert_eq!(inputs.len(), 4, "{inputs:?}");
        assert_eq!(inputs.iter().filter(|d| !**d).count(), 1, "{inputs:?}");
        assert_eq!(disabled(&mut app, "Auf diesem PC merken"), Some(true));
        frame(&mut app, vec![egui::Event::Text("123456".into())]);
        let l = app.login.as_ref().unwrap();
        assert_eq!(l.otp, "123456", "Fokus im OTP-Feld");
        assert!(l.password.is_empty());
        frame(&mut app, vec![enter()]);
        assert!(app.login_pending.is_some(), "Enter meldet an");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Sichtbare Eingabefelder (auch für Kennwörter) in der Mitte des Fensters (Anmeldebildschirm,
    /// ohne die Suchfelder des Hauptfensters dahinter), je ob gesperrt.
    fn text_inputs(app: &mut App) -> Vec<bool> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| super::ui(app, ui));
        out.textures_delta.clear();
        let Some(upd) = out.platform_output.accesskit_update else { return Vec::new() };
        upd.nodes
            .iter()
            .filter(|(_, n)| matches!(n.role(), egui::Role::TextInput | egui::Role::PasswordInput))
            .filter(|(_, n)| n.bounds().is_some_and(|b| b.x1 - b.x0 > 1.0 && b.x0 > 360.0 && b.x1 < 840.0 && b.y0 > 150.0 && b.y1 < 650.0))
            .map(|(_, n)| n.is_disabled())
            .collect()
    }

    /// Datei > "Datenbank auf Server öffnen ..." steht direkt unter "Datenbank öffnen ...", ist
    /// auch ohne Datenbank bedienbar und öffnet den Dialog.
    #[test]
    fn file_menu_has_server_open() {
        let (mut app, dir, _g) = app_in("server-open");
        let (open, server) = (t("Datenbank öffnen ...", "Open database ..."), t("Datenbank auf Server öffnen ...", "Open database on server ..."));
        let labels: Vec<String> = file_menu_labels(&app).into_iter().map(|(l, _)| l).collect();
        let at = labels.iter().position(|l| l == open).expect("Datenbank öffnen");
        assert_eq!(labels.get(at + 1).map(String::as_str), Some(server));
        app.close_db();
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let p = center_of(&mut app, t("Datei", "File")).expect("Menü Datei");
        click_at(&mut app, p);
        let (a, b) = (center_of(&mut app, open).expect("Datenbank öffnen"), center_of(&mut app, server).expect("Server-Eintrag gezeichnet"));
        assert!(b.y > a.y && b.y - a.y < 30.0, "direkt darunter: {a:?} {b:?}");
        assert_eq!(disabled(&mut app, server), Some(false), "ohne Datenbank bedienbar");
        click_at(&mut app, b);
        assert_eq!(dialog_count(&app), 1, "Dialog offen");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Datei > "Auf Server umziehen ..." steht über "Backup", ist bei der offenen
    /// Datenbankdatei (Admin) bedienbar und öffnet den Dialog, ohne Datenbank ausgegraut.
    #[test]
    fn file_menu_has_move_to_server() {
        let (mut app, dir, _g) = app_in("move-to-server");
        let (moving, below) = (t("Auf Server umziehen ...", "Move to server ..."), "Backup");
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let p = center_of(&mut app, t("Datei", "File")).expect("Menü Datei");
        click_at(&mut app, p);
        let (a, b) = (center_of(&mut app, moving).expect("Eintrag gezeichnet"), center_of(&mut app, below).expect("Backup"));
        assert!(b.y > a.y && b.y - a.y < 40.0, "direkt darüber: {a:?} {b:?}");
        assert_eq!(disabled(&mut app, moving), Some(false), "Datenbankdatei, Admin");
        click_at(&mut app, a);
        assert_eq!(dialog_count(&app), 1, "Dialog offen");
        app.dialogs.clear();
        app.close_db();
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let p = center_of(&mut app, t("Datei", "File")).expect("Menü Datei");
        click_at(&mut app, p);
        assert_eq!(disabled(&mut app, moving), Some(true), "ohne Datenbank ausgegraut");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Menüeinträge des Kontextmenüs einer Verbindung (Accesskit-Beschriftungen)
    fn conn_menu_labels(app: &mut App, id: &str) -> Vec<String> {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| conn_menu(app, ui, id));
        out.textures_delta.clear();
        let upd = out.platform_output.accesskit_update.expect("accesskit");
        upd.nodes.iter().filter_map(|(_, n)| n.label().map(|l| l.to_string())).collect()
    }

    /// Tab-Kontextmenü einer VNC-Sitzung im eingebauten Viewer: eigene Einträge, keine der
    /// Webseiten und keine, die ein fremdes Fenster brauchen.
    #[test]
    fn vnc_tab_menu() {
        let (_g, mut app) = crate::testutil::demo_app("vnc-menu", None);
        app.keyseqs.push(KeySequence { id: "k".into(), name: "Folge".into(), ..Default::default() });
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Vnc);
        c.name = "vnc".into();
        c.target = "srv1".into();
        app.save_conn(c.clone());
        app.connect(&c.id, None);
        let Some(Tab::Session { id }) = app.tabs.last() else { panic!("Tab") };
        let id = *id;
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| session_tab_menu(&mut app, ui, id));
        out.textures_delta.clear();
        let labels: Vec<String> = out.platform_output.accesskit_update.expect("accesskit").nodes.iter().filter_map(|(_, n)| n.label().map(String::from)).collect();
        for want in ["Strg+Alt+Entf senden", "Nur ansehen", "Neu verbinden", "Schließen"] {
            assert!(labels.iter().any(|l| l == want), "{want} fehlt: {labels:?}");
        }
        for no in ["Aktualisieren", "BN & KW setzen", "OTP-Code kopieren", "Zwischenablage senden (Text)", "Tastenfolgen", "Als eigenes Fenster lösen"] {
            assert!(!labels.iter().any(|l| l == no), "{no}: {labels:?}");
        }
    }

    /// Start über eine Verknüpfung: gibt es die Verbindung nicht (mehr), kommt eine Meldung statt
    /// nichts, und es öffnet sich keine Sitzung.
    #[test]
    fn start_with_missing_connection_explains() {
        let (_g, mut app) = crate::testutil::demo_app("start-missing", None);
        let tabs = app.tabs.len();
        app.connect_start("99999999-2222-3333-4444-555555555555");
        assert_eq!(app.new_dialogs.len(), 1, "unbekannt");
        let id = app.conns.iter().find(|c| !c.deleted).map(|c| c.id.clone()).unwrap();
        app.conn_mut(&id).unwrap().deleted = true;
        app.connect_start(&id);
        assert_eq!(app.new_dialogs.len(), 2, "gelöscht");
        assert_eq!(app.tabs.len(), tabs);
    }

    #[test]
    fn conn_menu_has_personal_display_for_rdp() {
        let (_g, mut app) = crate::testutil::demo_app("t5-menu", None);
        let want = "Meine Anzeige für diese Verbindung...";
        let rdp = app.conns.iter().find(|c| !c.deleted && c.protocol == Protocol::Rdp).map(|c| c.id.clone()).expect("RDP");
        let mut v = Connection::new(ROOT_FOLDER, Protocol::Vnc);
        v.name = "vnc-test".into();
        v.target = "vnc-test.invalid".into();
        let other = v.id.clone();
        app.save_conn(v);
        assert!(conn_menu_labels(&mut app, &rdp).iter().any(|l| l == "Sitzung"), "RDP hat das Untermenü");
        assert!(!conn_menu_labels(&mut app, &other).iter().any(|l| l == "Sitzung"), "Nicht-RDP ohne");
        let c = app.conn(&rdp).cloned().unwrap();
        let labels: Vec<String> = menu_rows(|ui| conn_session_menu(&mut app, ui, &c));
        assert_eq!(labels, ["Sitzungen anzeigen", "Abmelden", want, "Verbinden, sobald erreichbar"]);
        let c = app.conn(&other).cloned().unwrap();
        let labels = menu_rows(|ui| conn_more_menu(&mut app, ui, &c, true));
        assert_eq!(labels[..6], ["Ping", "WakeOnLAN", "Desktopverknüpfung", if c.jumplist { "Jumplist entfernen" } else { "Jumplist anzeigen" }, "Sortieren", "VerbindungsID"], "für jede Verbindungsart");
    }

    /// Zeilen eines Menüs von oben nach unten.
    fn menu_rows(content: impl FnMut(&mut Ui)) -> Vec<String> {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, content);
        out.textures_delta.clear();
        let mut rows: Vec<(f64, String)> = out.platform_output.accesskit_update.expect("accesskit").nodes.iter().filter_map(|(_, n)| Some((n.bounds()?.y0, n.label()?.trim().to_string()))).collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        rows.into_iter().map(|r| r.1).collect()
    }

    /// Kontextmenü einer Verbindung: das Häufige oben, der Rest in Untermenüs, nichts doppelt.
    #[test]
    fn conn_menu_is_short() {
        let (_g, mut app) = crate::testutil::demo_app("menu-order", None);
        let id = app.conns.iter().find(|c| !c.deleted && c.protocol == Protocol::Rdp && !app.is_favorite(&c.id)).map(|c| c.id.clone()).expect("RDP");
        let names = menu_rows(|ui| conn_menu(&mut app, ui, &id));
        assert_eq!(names, ["Verbinden", "Verbinden mit", "Trennen", "Bearbeiten", "Kopieren", "Duplizieren", "Löschen", "Zu Favoriten hinzufügen", "Sitzung", "Anwendungen", "Weiteres"]);
    }

    /// Rückfrage mit Umfang, danach holt Strg+Z genau das Gelöschte zurück: was schon vorher weg war,
    /// bleibt weg, und nach mehreren Schritten kommt der jüngste zuerst.
    #[test]
    fn delete_counts_and_undo_restores_exactly() {
        let (mut app, dir, _g) = app_in("undo-delete");
        let f = Folder::new(ROOT_FOLDER, "Kunden");
        app.save_folder(f.clone());
        let sub = Folder::new(&f.id, "Alt");
        app.save_folder(sub.clone());
        let a = add_named(&mut app, &f.id, "A");
        let b = add_named(&mut app, &sub.id, "B");
        let old = add_named(&mut app, &sub.id, "Früher gelöscht");
        app.delete_node(&Node::Conn(old.clone()));
        let single = add_named(&mut app, ROOT_FOLDER, "Einzeln");
        let node = Node::Folder(f.id.clone());
        assert_eq!(app.describe(&node), "Ordner 'Kunden' mit 2 Verbindungen und einem Unterordner");
        assert_eq!(app.describe(&Node::Folder(sub.id.clone())), "Ordner 'Alt' mit einer Verbindung");
        assert!(app.undo_step().is_none(), "nur Löschen im Baum zählt");
        let gone = |app: &App| {
            let conns = [&a, &b, &old, &single].map(|id| app.conn(id).unwrap().deleted);
            (conns, [&f.id, &sub.id].map(|id| app.folder(id).unwrap().deleted))
        };
        // Über die echte Rückfrage
        app.selected = Some(node.clone());
        app.tree_focus = true;
        frame_with_dialogs(&mut app, vec![key(egui::Key::Delete, egui::Modifiers::NONE)]);
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        assert_eq!(gone(&app), ([false, false, true, false], [false, false]), "erst nach Ja");
        click_with_dialogs(&mut app, "Ja");
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        assert_eq!(gone(&app), ([true, true, true, false], [true, true]));
        delete_now(&mut app, &Node::Conn(single.clone()));
        assert_eq!(gone(&app), ([true, true, true, true], [true, true]));
        // Knopf in der Statusleiste holt den jüngsten Schritt zurück, Strg+Z den davor
        let p = center_of(&mut app, "Rückgängig").expect("Knopf in der Statusleiste");
        click_at(&mut app, p);
        assert_eq!(gone(&app), ([true, true, true, false], [true, true]));
        assert!(center_of(&mut app, "Rückgängig").is_none(), "andere Meldung, kein Knopf");
        app.tree_focus = true;
        frame(&mut app, vec![key(egui::Key::Z, egui::Modifiers::CTRL)]);
        assert_eq!(gone(&app), ([false, false, true, false], [false, false]));
        assert_eq!(app.selected, Some(node));
        assert!(app.undo_step().is_none());
        app.reload_all();
        assert_eq!(gone(&app), ([false, false, true, false], [false, false]), "gespeichert");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Zwischen Löschen und Rückgängig kann der Ordner darüber gelöscht (kommt mit zurück) oder der
    /// Eintrag endgültig entfernt sein (kein Angebot mehr).
    #[test]
    fn undo_after_other_changes() {
        let (mut app, dir, _g) = app_in("undo-later");
        let f = Folder::new(ROOT_FOLDER, "F");
        app.save_folder(f.clone());
        let a = add_named(&mut app, &f.id, "A");
        delete_now(&mut app, &Node::Conn(a.clone()));
        app.delete_node(&Node::Folder(f.id.clone()));
        app.undo_last_delete();
        assert!(!app.conn(&a).unwrap().deleted && !app.folder(&f.id).unwrap().deleted, "Ordner darüber kommt mit");
        delete_now(&mut app, &Node::Conn(a.clone()));
        app.db.purge_deleted().unwrap();
        app.reload_all();
        assert!(app.conn(&a).is_none() && app.undo_step().is_none(), "bereinigt");
        app.undo_last_delete();
        assert!(app.new_dialogs.is_empty());
        // Von Hand Wiederhergestelltes zählt nicht mehr
        delete_now(&mut app, &Node::Folder(f.id.clone()));
        restore_node(&mut app, &Node::Folder(f.id.clone()));
        assert!(app.undo_step().is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Rechte können seit dem Löschen weg sein: dann eine Meldung, und nichts ändert sich.
    #[test]
    fn undo_needs_the_right_to_edit() {
        let (_g, mut app) = crate::testutil::demo_app("undo-right", Some("leser"));
        let id = app.conns.iter().find(|c| !c.deleted && !app.in_personal(&c.parent)).map(|c| c.id.clone()).unwrap();
        delete_now(&mut app, &Node::Conn(id.clone()));
        assert!(!app.conn(&id).unwrap().deleted && app.undo_step().is_none(), "Leser löscht nichts");
    }

    /// Menü Bearbeiten: genau diese neun Einträge, "Einträge wiederherstellen" steht nicht mehr in
    /// Aufgaben.
    #[test]
    fn edit_menu_labels_match_spec() {
        let (mut app, dir, _g) = app_in("edit-labels");
        let want = ["Neue Verbindung ...", "Neuer Ordner ...", "Kopieren", "Einfügen", "Duplizieren", "Umbenennen", "Löschen", "Löschen rückgängig", "Einträge wiederherstellen"];
        assert_eq!(edit_menu_labels(&app), want);
        assert!(!show_menu_labels().iter().any(|l| l.contains("wiederherstellen")), "nicht unter Anzeigen");
        app.restore_mode = true;
        assert_eq!(edit_menu_labels(&app).last().map(String::as_str), Some("Wiederherstellen beenden"));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Das Wort "Team" steht weder im Menü Datei (samt Untermenüs) noch auf dem Startbildschirm,
    /// auf Deutsch wie auf Englisch.
    #[test]
    fn no_team_word_in_menus() {
        /// Die Sprache gilt für den ganzen Prozess: auch bei einem Fehlschlag wieder Deutsch
        struct German;
        impl Drop for German {
            fn drop(&mut self) {
                crate::i18n::set_lang(crate::i18n::Lang::De);
            }
        }
        let (mut app, dir, _g) = app_in("no-team");
        let _german = German;
        app.close_db();
        assert!(app.no_db());
        for lang in [crate::i18n::Lang::De, crate::i18n::Lang::En] {
            crate::i18n::set_lang(lang);
            for _ in 0..3 {
                frame(&mut app, Vec::new());
            }
            let menu: Vec<String> = file_menu_labels(&app).into_iter().flat_map(|(l, subs)| std::iter::once(l).chain(subs)).collect();
            assert!(menu.iter().all(|l| !l.contains("Team") && !l.contains("team")), "{lang:?}: {menu:?}");
            let screen = all_labels(&mut app);
            assert!(screen.iter().any(|l| l == t("Datenbank öffnen", "Open database")), "Startbildschirm: {screen:?}");
            assert!(screen.iter().all(|l| !l.contains("Team") && !l.contains("team")), "{lang:?}: {screen:?}");
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Menü Bearbeiten folgt der Auswahl im Baum: ohne Auswahl sind Duplizieren, Umbenennen und
    /// Löschen ausgegraut, beim Wurzelordner Löschen; Duplizieren legt die Kopie in denselben
    /// Ordner und öffnet ihren Bearbeiten-Dialog.
    #[test]
    fn edit_menu_follows_selection() {
        let (mut app, dir, _g) = app_in("edit-menu");
        let id = add_server(&mut app);
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let menu = center_of(&mut app, t("Bearbeiten", "Edit")).expect("Menü Bearbeiten");
        click_at(&mut app, menu);
        for label in ["Duplizieren", "Umbenennen", "Löschen", "Kopieren"] {
            assert_eq!(disabled(&mut app, label), Some(true), "{label} ohne Auswahl");
        }
        assert_eq!(disabled(&mut app, "Neue Verbindung ..."), Some(false));
        frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        app.selected = Some(Node::Folder(ROOT_FOLDER.into()));
        click_at(&mut app, menu);
        assert_eq!(disabled(&mut app, "Löschen"), Some(true), "Wurzelordner");
        assert_eq!(disabled(&mut app, "Umbenennen"), Some(false));
        frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        app.selected = Some(Node::Conn(id.clone()));
        click_at(&mut app, menu);
        assert_eq!(disabled(&mut app, "Löschen"), Some(false));
        let dup = center_of(&mut app, "Duplizieren").expect("Duplizieren");
        let before = live_conns(&app);
        click_at(&mut app, dup);
        assert_eq!(live_conns(&app), before + 1, "Kopie angelegt");
        let copy = app.conns.iter().find(|c| !c.deleted && c.id != id).expect("Kopie");
        assert_eq!(copy.parent, ROOT_FOLDER, "im selben Ordner");
        assert_eq!(dialog_count(&app), 1, "Bearbeiten-Dialog der Kopie");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Strg+C, Strg+V, Strg+D, F2 und Entf wirken, wenn der Baum den Fokus hat, nicht in einem
    /// Textfeld und nicht nach einem Klick außerhalb des Baums.
    /// Entf und F2 im Dateitransfer gelten der gewählten Datei, nie der Verbindung im Baum
    #[cfg(windows)]
    #[test]
    fn transfer_keys_leave_the_tree_alone() {
        let (mut app, dir, _g) = app_in("transfer-keys");
        let id = add_server(&mut app);
        app.demo_transfer();
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let n = live_conns(&app);
        let row = center_of(&mut app, "Server1").expect("Zeile im Baum");
        click_at(&mut app, row);
        assert_eq!(app.selected, Some(Node::Conn(id)));
        let file = center_of(&mut app, "robots.txt").expect("Datei auf dem Server");
        click_at(&mut app, file);
        let sid = app.active_session().unwrap();
        let chosen = |app: &mut App| app.sessions.transfer_mut(sid).unwrap().remote.selected.iter().cloned().collect::<Vec<_>>();
        assert_eq!(chosen(&mut app), ["robots.txt"]);
        frame(&mut app, vec![key(egui::Key::ArrowDown, egui::Modifiers::NONE)]);
        assert_eq!(chosen(&mut app), ["wartung.html"]);
        for k in [egui::Key::F2, egui::Key::Delete] {
            frame(&mut app, vec![key(k, egui::Modifiers::NONE)]);
            assert_eq!(dialog_count(&app), 1, "{k:?} öffnet den Dialog der Datei");
            assert!(app.rename.is_none());
            clear_dialogs(&mut app);
            frame(&mut app, Vec::new());
        }
        assert_eq!(live_conns(&app), n);
        // Fokus wieder im Baum: die Tasten gehen nicht mehr an die Dateien
        click_at(&mut app, row);
        frame(&mut app, vec![key(egui::Key::ArrowUp, egui::Modifiers::NONE)]);
        assert_eq!(chosen(&mut app), ["wartung.html"]);
        // Offene Warteschlange: Schließen fragt erst
        let tab = app.active_tab;
        app.close_tab(tab);
        assert_eq!(dialog_count(&app), 1);
        assert!(app.sessions.get(sid).is_some_and(|s| s.state != crate::session::SessState::Closed));
        clear_dialogs(&mut app);
        app.sessions.transfer_mut(sid).unwrap().drop_ok = true;
        app.close_tab(tab);
        app.tick_sessions();
        assert_eq!(dialog_count(&app), 0);
        assert!(app.sessions.get(sid).is_none_or(|s| s.state == crate::session::SessState::Closed));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Editor im Dateitransfer: Tasten gehen an ihn und nicht an Dateien oder Baum, Schließen fragt bei
    /// geändertem Text, ein Klick daneben gibt die Tasten zurück
    #[cfg(windows)]
    #[test]
    fn transfer_editor_keeps_its_keys() {
        use egui::{Key, Modifiers};
        let (mut app, dir, _g) = app_in("transfer-editor");
        add_server(&mut app);
        app.demo_transfer();
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let sid = app.active_session().unwrap();
        let show = |app: &mut App, ev: Vec<egui::Event>| {
            let ctx = app.ctx.clone();
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), events: ev, ..Default::default() };
            let out = ctx.run_ui(raw, |ui| {
                super::ui(app, ui);
                crate::transfer::editor::show_open(app, ui.ctx());
            });
            { out }.textures_delta.clear();
        };
        let file = center_of(&mut app, "robots.txt").expect("Datei auf dem Server");
        click_at(&mut app, file);
        app.sessions.transfer_mut(sid).unwrap().demo_editor(false);
        for _ in 0..4 {
            show(&mut app, Vec::new());
        }
        assert!(app.sessions.transfer_mut(sid).unwrap().editor_has_keys());
        let n = app.sessions.transfer_mut(sid).unwrap().editors[0].text.chars().count();
        // Entf löscht ein Zeichen, keine Datei, F2 und Strg+W tun nichts
        show(&mut app, vec![key(Key::Delete, Modifiers::NONE)]);
        show(&mut app, vec![key(Key::F2, Modifiers::NONE), key(Key::W, Modifiers::CTRL)]);
        show(&mut app, vec![egui::Event::Text("ü".into())]);
        assert_eq!((dialog_count(&app), app.tabs.len()), (0, 1));
        assert!(app.sessions.transfer_mut(sid).unwrap().editors[0].text.starts_with("üerver {"));
        assert_eq!(app.sessions.transfer_mut(sid).unwrap().editors[0].text.chars().count(), n);
        // Suchen: Strg+F, Begriff tippen, Enter wählt den Treffer; Esc schließt nur die Leiste
        show(&mut app, vec![key(Key::F, Modifiers::CTRL)]);
        for _ in 0..2 {
            show(&mut app, Vec::new());
        }
        show(&mut app, vec![egui::Event::Text("listen".into())]);
        show(&mut app, vec![key(Key::Enter, Modifiers::NONE)]);
        for _ in 0..2 {
            show(&mut app, Vec::new());
        }
        show(&mut app, vec![key(Key::Escape, Modifiers::NONE)]);
        for _ in 0..2 {
            show(&mut app, Vec::new());
        }
        assert_eq!(app.sessions.transfer_mut(sid).unwrap().editors.len(), 1, "Esc schließt den Editor nicht");
        show(&mut app, vec![egui::Event::Text("X".into())]);
        assert!(app.sessions.transfer_mut(sid).unwrap().editors[0].text.contains("    X 443 ssl;"), "der Treffer war gewählt: {}", app.sessions.transfer_mut(sid).unwrap().editors[0].text);
        // Große Datei: erst nur ansehen, Tippen ändert nichts, die Suche findet auch weit unten
        let long = "Zeile mit Text\n".repeat(30_000) + "Nadel\n";
        let doc = crate::transfer::text::decode(long.as_bytes(), crate::transfer::text::Eol::Lf).unwrap();
        let target = crate::transfer::editor::Target::Remote { path: "/l".into(), edit: 0 };
        app.sessions.transfer_mut(sid).unwrap().editors.push(crate::transfer::editor::Editor::new(99, target, "groß.log".into(), doc, 1));
        for _ in 0..4 {
            show(&mut app, Vec::new());
        }
        show(&mut app, vec![egui::Event::Text("X".into()), key(Key::Delete, Modifiers::NONE)]);
        show(&mut app, vec![key(Key::F, Modifiers::CTRL)]);
        for _ in 0..2 {
            show(&mut app, Vec::new());
        }
        show(&mut app, vec![egui::Event::Text("nadel".into())]);
        show(&mut app, vec![key(Key::Enter, Modifiers::NONE)]);
        for _ in 0..2 {
            show(&mut app, Vec::new());
        }
        let ed = app.sessions.transfer_mut(sid).unwrap().editors.pop().unwrap();
        assert!(!ed.modified() && ed.selection() == (450_000, 450_005), "{:?}", ed.selection());
        // Schließen des Tabs fragt
        app.close_tab(0);
        assert_eq!((dialog_count(&app), app.tabs.len()), (1, 1));
        clear_dialogs(&mut app);
        show(&mut app, Vec::new());
        // Klick neben den Editor gibt die Tasten ab, danach gehen sie wieder an die Dateien
        let at = pos2(40.0, 600.0);
        for pressed in [true, false] {
            show(&mut app, vec![egui::Event::PointerMoved(at), egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
        }
        assert!(!app.sessions.transfer_mut(sid).unwrap().editor_has_keys());
        app.sessions.transfer_mut(sid).unwrap().editors.clear();
        show(&mut app, Vec::new());
        click_at(&mut app, file);
        frame(&mut app, vec![key(Key::F2, Modifiers::NONE)]);
        assert_eq!(dialog_count(&app), 1);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// "Dateien öffnen": eigener Tab neben dem Terminal, die Verbindung selbst gilt nicht als verbunden
    #[cfg(windows)]
    #[test]
    fn open_files_from_an_ssh_connection() {
        let (mut app, dir, _g) = app_in("transfer-files");
        let id = add_server(&mut app);
        app.open_files(&id);
        assert!(app.tabs.is_empty(), "nur für SSH");
        let mut c = app.conn(&id).cloned().unwrap();
        c.protocol = crate::model::Protocol::Putty;
        c.target = "127.0.0.1:1".into();
        app.save_conn(c);
        app.open_files(&id);
        app.open_files(&id);
        assert_eq!(app.tabs.len(), 1, "derselbe Tab kommt wieder nach vorn");
        let s = app.sessions.list.last().unwrap();
        assert!(s.transfer.is_some() && s.title.contains("Server1") && s.title != "Server1", "{}", s.title);
        assert!(app.sessions.for_connection(&id).is_empty(), "Verbinden und Trennen meinen das Terminal");
        // Gesperrt: keine Rückfrage auf dem Sperrbildschirm
        app.locked = true;
        for _ in 0..3 {
            app.tick_sessions();
        }
        assert_eq!(dialog_count(&app), 0);
        app.locked = false;
        app.tick_sessions();
        assert_eq!(dialog_count(&app), 1, "Anmeldung fehlt, jetzt wird gefragt");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_shortcuts_need_tree_focus() {
        let (mut app, dir, _g) = app_in("tree-keys");
        let id = add_server(&mut app);
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let ctrl = egui::Modifiers::CTRL;
        let none = egui::Modifiers::NONE;
        let row = center_of(&mut app, "Server1").expect("Zeile im Baum");
        let all_keys = |app: &mut App| {
            for ev in [egui::Event::Copy, key(egui::Key::V, ctrl), key(egui::Key::D, ctrl), key(egui::Key::F2, none), key(egui::Key::Delete, none)] {
                frame(app, vec![ev]);
            }
        };
        let untouched = |app: &App, n: usize, why: &str| {
            assert!(app.clipboard_conn.is_none() && app.rename.is_none() && dialog_count(app) == 0, "{why}");
            assert_eq!(live_conns(app), n, "{why}");
        };
        let n = live_conns(&app);
        // Baum angeklickt, dann Fokus im Suchfeld: nichts
        click_at(&mut app, row);
        app.ctx.memory_mut(|m| m.request_focus(egui::Id::new("search_box")));
        frame(&mut app, Vec::new());
        all_keys(&mut app);
        untouched(&app, n, "Textfeld fokussiert");
        app.ctx.memory_mut(|m| m.surrender_focus(egui::Id::new("search_box")));
        // Klick außerhalb des Baums (leerer Dokumentbereich): nichts
        click_at(&mut app, pos2(800.0, 500.0));
        app.selected = Some(Node::Conn(id.clone()));
        all_keys(&mut app);
        untouched(&app, n, "Baum ohne Fokus");
        // Baum fokussiert: jedes Kürzel wirkt
        click_at(&mut app, row);
        frame(&mut app, vec![egui::Event::Copy]);
        assert_eq!(app.clipboard_conn.as_deref(), Some(id.as_str()), "Strg+C");
        frame(&mut app, vec![key(egui::Key::V, ctrl)]);
        assert_eq!((live_conns(&app), dialog_count(&app)), (n + 1, 1), "Strg+V");
        clear_dialogs(&mut app);
        app.selected = Some(Node::Conn(id.clone()));
        frame(&mut app, Vec::new());
        frame(&mut app, vec![key(egui::Key::D, ctrl)]);
        assert_eq!((live_conns(&app), dialog_count(&app)), (n + 2, 1), "Strg+D");
        clear_dialogs(&mut app);
        app.selected = Some(Node::Conn(id.clone()));
        frame(&mut app, Vec::new());
        frame(&mut app, vec![key(egui::Key::Delete, none)]);
        assert_eq!(dialog_count(&app), 1, "Entf fragt nach");
        clear_dialogs(&mut app);
        frame(&mut app, Vec::new());
        frame(&mut app, vec![key(egui::Key::F2, none)]);
        assert!(app.rename.is_some(), "F2 benennt um");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dialog, der sich beim ersten Zeigen schließt.
    struct ClosesAtOnce;
    impl crate::app::DialogView for ClosesAtOnce {
        fn show(&mut self, _ctx: &egui::Context, _app: &mut App) -> bool {
            false
        }
    }

    /// Ein Bild samt Dialogen, wie im Hauptfenster.
    fn frame_with_dialogs(app: &mut App, events: Vec<egui::Event>) {
        let ctx = app.ctx.clone();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), events, ..Default::default() };
        ctx.run_ui(raw, |ui| {
            super::ui(app, ui);
            app.run_dialogs(ui.ctx());
        })
        .textures_delta
        .clear();
    }

    /// Nach dem Öffnen der Datenbank und nach dem Schließen eines Dialogs hat der Baum den Fokus
    /// wieder: F2 wirkt ohne Klick.
    #[test]
    fn tree_focus_after_open_and_dialog() {
        let (mut app, dir, _g) = app_in("focus-return");
        let id = add_server(&mut app);
        app.selected = Some(Node::Conn(id.clone()));
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        frame(&mut app, vec![key(egui::Key::F2, egui::Modifiers::NONE)]);
        assert!(app.rename.is_some(), "F2 nach dem Öffnen");
        app.rename = None;
        // Klick außerhalb nimmt den Fokus, ein Dialog geht auf und wieder zu
        click_at(&mut app, pos2(800.0, 500.0));
        assert!(!app.tree_focus);
        app.open_dialog(Box::new(ClosesAtOnce));
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        assert_eq!(dialog_count(&app), 0);
        app.selected = Some(Node::Conn(id));
        frame_with_dialogs(&mut app, vec![key(egui::Key::F2, egui::Modifiers::NONE)]);
        assert!(app.rename.is_some(), "F2 nach dem Dialog");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Adressleiste einer Webseite: nur mit Haken, nimmt der Seite oben Platz weg, lässt sich im Tab umschalten.
    /// Getipptes bleibt bei einer falschen Adresse stehen, Esc verwirft es.
    #[cfg(windows)]
    #[test]
    fn web_address_bar() {
        let (mut app, dir, _g) = app_in("webbar");
        let mut c = crate::model::Connection::new(crate::model::ROOT_FOLDER, crate::model::Protocol::Web);
        c.target = "https://portal.invalid/start".into();
        let mut spec = app.build_spec(&c, None);
        let id = app.sessions.start(spec.clone(), false).unwrap();
        app.tabs.push(Tab::Session { id });
        app.active_tab = app.tabs.len() - 1;
        frame(&mut app, Vec::new());
        let without = app.tab_rect.unwrap();
        let copy = t("Adresse kopieren", "Copy address");
        assert!(center_of(&mut app, copy).is_none(), "ab Werk aus");
        let ProtoSettings::Web(w) = &mut spec.settings else { panic!() };
        w.address_bar = true;
        let id = app.sessions.start(spec, false).unwrap();
        app.tabs.push(Tab::Session { id });
        app.active_tab = app.tabs.len() - 1;
        for _ in 0..2 {
            frame(&mut app, Vec::new());
        }
        let with = app.tab_rect.unwrap();
        assert!(with.top() > without.top() + 20.0 && with.bottom() == without.bottom() && with.width() == without.width(), "{without:?} {with:?}");
        let field = center_of(&mut app, "https://portal.invalid/start").expect("Adresse");
        assert!(field.y < with.top() && center_of(&mut app, copy).is_some_and(|p| p.y < with.top()));
        // Ein Klick wählt alles, Tippen ersetzt die Adresse
        click_at(&mut app, field);
        let typed = |app: &App| app.sessions.get(id).unwrap().web.as_ref().unwrap().typed.clone();
        frame(&mut app, vec![egui::Event::Text("javascript:alert(1)".into())]);
        assert_eq!(typed(&app).as_deref(), Some("javascript:alert(1)"));
        frame(&mut app, vec![enter()]);
        assert!(app.status.contains("javascript:alert(1)"), "{}", app.status);
        for _ in 0..2 {
            frame(&mut app, Vec::new());
        }
        assert_eq!(typed(&app).as_deref(), Some("javascript:alert(1)"), "bleibt zum Verbessern stehen");
        // Kurz in einem anderen Programm: das Getippte bleibt, auch danach
        for focused in [false, false, true] {
            let ctx = app.ctx.clone();
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), focused, events: vec![egui::Event::WindowFocused(focused)], ..Default::default() };
            ctx.run_ui(raw, |ui| super::ui(&mut app, ui)).textures_delta.clear();
            assert_eq!(typed(&app).as_deref(), Some("javascript:alert(1)"), "Fenster vorn: {focused}");
        }
        frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert_eq!(typed(&app), None);
        assert!(center_of(&mut app, "https://portal.invalid/start").is_some(), "wieder die der Seite");
        app.sessions.get_mut(id).unwrap().web.as_mut().unwrap().show_bar(false);
        frame(&mut app, Vec::new());
        assert_eq!(app.tab_rect.unwrap(), without, "im Tab ausgeblendet");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Verbinden gibt den Fokus an die Sitzung ab: danach wirken die Tasten des Baums nicht mehr.
    #[test]
    fn connecting_clears_tree_focus() {
        let (mut app, dir, _g) = app_in("focus-connect");
        let id = add_server(&mut app);
        // Nur mit dem Steuerelement im Tab: das entsteht erst in `tick_sessions`, hier startet nichts
        let c = app.conn(&id).cloned().unwrap();
        let spec = app.build_spec(&c, None);
        assert!(matches!(&spec.settings, ProtoSettings::Rdp(s) if crate::rdp_ax::uses_activex(s)), "kein mstsc im Test");
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let row = center_of(&mut app, "Server1").expect("Zeile im Baum");
        click_at(&mut app, row);
        assert!(app.tree_focus);
        frame(&mut app, vec![enter()]);
        assert!(matches!(app.tabs.last(), Some(Tab::Session { .. })), "Sitzung gestartet");
        assert!(!app.tree_focus, "Fokus bei der Sitzung");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ist eine Sitzung der aktive Tab, bleibt der Fokus dort, wenn der letzte Dialog schließt:
    /// die Tasten des Baums wirken dann nicht.
    #[test]
    fn dialog_close_keeps_session_focus() {
        let (mut app, dir, _g) = app_in("focus-session-dialog");
        let id = add_server(&mut app);
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let row = center_of(&mut app, "Server1").expect("Zeile im Baum");
        click_at(&mut app, row);
        frame(&mut app, vec![enter()]);
        assert!(matches!(app.tabs.get(app.active_tab), Some(Tab::Session { .. })) && !app.tree_focus);
        app.open_dialog(Box::new(ClosesAtOnce));
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        assert_eq!(dialog_count(&app), 0);
        assert!(!app.tree_focus, "Fokus bleibt bei der Sitzung");
        app.selected = Some(Node::Conn(id));
        frame_with_dialogs(&mut app, vec![key(egui::Key::F2, egui::Modifiers::NONE)]);
        assert!(app.rename.is_none(), "F2 wirkt nicht im Baum");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Knopf "Neue Verbindung" in der Werkzeugleiste (Schalter `ToolbarNewConnection`, Standard an)
    /// öffnet den Dialog für eine neue Verbindung.
    #[test]
    fn toolbar_new_connection_button() {
        let (mut app, dir, _g) = app_in("toolbar-new");
        assert!(app.cfg_bool("ToolbarNewConnection"), "Standard an");
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let p = center_of(&mut app, t("Neue Verbindung", "New connection")).expect("Knopf in der Werkzeugleiste");
        click_at(&mut app, p);
        assert_eq!(dialog_count(&app), 1, "Dialog Neue Verbindung");
        clear_dialogs(&mut app);
        app.set_cfg_bool("ToolbarNewConnection", false);
        assert!(center_of(&mut app, t("Neue Verbindung", "New connection")).is_none(), "abgeschaltet");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Knopf "Neuer Ordner" in der Werkzeugleiste (Schalter `ToolbarNewFolder`, Standard an) legt
    /// wie Bearbeiten > Neuer Ordner einen Ordner im Ordner der ausgewählten Verbindung an.
    #[test]
    fn toolbar_new_folder_button() {
        let (mut app, dir, _g) = app_in("toolbar-folder");
        assert!(app.cfg_bool("ToolbarNewFolder"), "Standard an");
        let sub = Folder::new(ROOT_FOLDER, "Sub");
        let sub_id = sub.id.clone();
        app.save_folder(sub);
        let mut c = Connection::new(&sub_id, Protocol::Rdp);
        c.name = "Server2".into();
        let conn_id = c.id.clone();
        app.save_conn(c);
        app.selected = Some(Node::Conn(conn_id));
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let label = t("Neuer Ordner", "New folder");
        let p = center_of(&mut app, label).expect("Knopf in der Werkzeugleiste");
        let neue = center_of(&mut app, t("Neue Verbindung", "New connection")).expect("Knopf Neue Verbindung");
        assert!((p.y - neue.y).abs() < 1.0 && p.x > neue.x, "rechts neben Neue Verbindung");
        click_at(&mut app, p);
        assert_eq!(dialog_count(&app), 1, "Dialog Neuer Ordner");
        // Name eintippen (das Feld hat den Fokus) und speichern
        for _ in 0..3 {
            frame_with_dialogs(&mut app, Vec::new());
        }
        frame_with_dialogs(&mut app, vec![egui::Event::Text("Neu1".into())]);
        let save = {
            let ctx = app.ctx.clone();
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                super::ui(&mut app, ui);
                app.run_dialogs(ui.ctx());
            });
            out.textures_delta.clear();
            let upd = out.platform_output.accesskit_update.expect("accesskit");
            let b = upd.nodes.iter().filter(|(_, n)| n.label() == Some(t("Speichern", "Save"))).filter_map(|(_, n)| n.bounds()).next().expect("Knopf Speichern");
            pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32)
        };
        for ev in [
            egui::Event::PointerMoved(save),
            egui::Event::PointerButton { pos: save, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            egui::Event::PointerButton { pos: save, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
        ] {
            frame_with_dialogs(&mut app, vec![ev]);
        }
        let f = app.folders.iter().find(|f| f.name == "Neu1").expect("Ordner angelegt");
        assert_eq!(f.parent, sub_id, "im Ordner der ausgewählten Verbindung");
        clear_dialogs(&mut app);
        app.set_cfg_bool("ToolbarNewFolder", false);
        assert!(center_of(&mut app, label).is_none(), "abgeschaltet");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Kopie in einen anderen Bereich: eigene Zugangsdaten und Einstellungen bekommen den Bereich
    /// des Ziels, Gruppenzuordnungen außerhalb entfallen mit Meldung. Ziehen im Baum
    /// (`move_node`) nimmt die eigenen Zeilen mit.
    #[test]
    fn paste_into_other_scope() {
        let (mut app, dir, _g) = app_in("paste-scope");
        let a = Folder::new(ROOT_FOLDER, "A");
        let b = Folder::new(ROOT_FOLDER, "B");
        app.save_folder(a.clone());
        app.save_folder(b.clone());
        app.db.file().unwrap().set_folder_access(&a.id, true, vec![]).unwrap();
        app.reload_all();
        let own = Credential::new(Protocol::Rdp, false);
        let own_p = SettingProfile::new(Protocol::Rdp, false);
        app.save_cred(own.clone());
        app.save_profile(own_p.clone());
        let mut g = Credential::new(Protocol::Rdp, true);
        g.name = "Gruppe B".into();
        g.scope = b.id.clone();
        app.save_cred(g.clone());
        let mut c1 = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c1.credential = Some(own.id.clone());
        c1.setting = Some(own_p.id.clone());
        app.save_conn(c1.clone());
        let mut c2 = Connection::new(&b.id, Protocol::Rdp);
        c2.credential = Some(g.id.clone());
        app.save_conn(c2.clone());
        let scope_of = |app: &App, cred: Option<&String>, prof: Option<&String>| {
            (
                cred.and_then(|id| app.db.load_credentials().into_iter().find(|x| &x.id == id)).map(|x| x.scope),
                prof.and_then(|id| app.db.load_settings().into_iter().find(|x| &x.id == id)).map(|x| x.scope),
            )
        };

        let nid = copied(&mut app, &c1.id, &a.id);
        let n = app.conn(&nid).cloned().unwrap();
        assert!(n.credential.is_some() && n.credential != c1.credential && n.setting != c1.setting);
        assert_eq!(scope_of(&app, n.credential.as_ref(), n.setting.as_ref()), (Some(a.id.clone()), Some(a.id.clone())));
        assert_eq!(dialog_count(&app), 0);
        // Die Vorlage bleibt in der Wurzel
        assert_eq!(scope_of(&app, c1.credential.as_ref(), c1.setting.as_ref()), (Some(ROOT_FOLDER.into()), Some(ROOT_FOLDER.into())));

        let nid = copied(&mut app, &c2.id, &a.id);
        assert_eq!(app.conn(&nid).unwrap().credential, None);
        assert_eq!(dialog_count(&app), 1, "Meldung über entfallene Zuordnung");
        clear_dialogs(&mut app);
        // Im selben Bereich bleibt die Zuordnung
        let nid = copied(&mut app, &c2.id, &b.id);
        assert_eq!(app.conn(&nid).unwrap().credential, Some(g.id.clone()));
        assert_eq!(dialog_count(&app), 0);

        // Ziehen in A: eigene Zeilen wandern mit, die Gruppenzuordnung aus B entfällt mit Meldung
        move_node(&mut app, Node::Conn(c1.id.clone()), &a.id);
        assert_eq!(app.conn(&c1.id).unwrap().parent, a.id);
        assert_eq!(scope_of(&app, c1.credential.as_ref(), c1.setting.as_ref()), (Some(a.id.clone()), Some(a.id.clone())));
        move_node(&mut app, Node::Conn(c2.id.clone()), &a.id);
        assert_eq!(app.conn(&c2.id).unwrap().credential, None);
        assert_eq!(dialog_count(&app), 1);
        clear_dialogs(&mut app);
        // Ordner ziehen geht über `move_folder`: B in A, geschützte Ordner bleiben stehen
        move_node(&mut app, Node::Folder(b.id.clone()), &a.id);
        assert_eq!(app.folder(&b.id).unwrap().parent, a.id);
        assert_eq!(app.db.file().unwrap().scope_of(&b.id), Some(a.id.clone()));
        let x = Folder::new(ROOT_FOLDER, "X");
        app.save_folder(x.clone());
        move_node(&mut app, Node::Folder(a.id.clone()), &x.id);
        assert_eq!(app.folder(&a.id).unwrap().parent, ROOT_FOLDER);
        assert_eq!(dialog_count(&app), 1, "Fehlermeldung");
        app.db.file().unwrap().verify_audit().unwrap();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- Favoriten -------------------------------------------------------------

    fn fav_label() -> &'static str {
        t("Favoriten", "Favorites")
    }

    /// Verbindung `name` im Ordner `parent`, ihre Kennung.
    fn add_named(app: &mut App, parent: &str, name: &str) -> String {
        let mut c = Connection::new(parent, Protocol::Rdp);
        c.name = name.into();
        let id = c.id.clone();
        app.save_conn(c);
        id
    }

    /// Senkrechte Mitte der sichtbaren Zeilen mit dieser Beschriftung, von oben nach unten.
    fn rows_y(app: &mut App, label: &str) -> Vec<f32> {
        let mut v: Vec<f32> = bounds_with_label(app, label).iter().map(|r| r.center().y).collect();
        v.sort_by(|a, b| a.total_cmp(b));
        v
    }

    /// Bilder ohne Eingabe, bis ein Doppelklick-Fenster von egui sicher vorbei ist.
    fn settle(app: &mut App) {
        for _ in 0..25 {
            frame(app, Vec::new());
        }
    }

    /// Ohne Favoriten sieht der Baum aus wie bisher: keine Kopfzeile, jede Verbindung einmal.
    #[test]
    fn favorites_section_hidden_without_favorites() {
        let (mut app, dir, _g) = app_in("fav-hidden");
        add_server(&mut app);
        settle(&mut app);
        assert!(center_of(&mut app, fav_label()).is_none(), "keine Kopfzeile");
        assert_eq!(rows_y(&mut app, "Server1").len(), 1);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Hinzufügen über das Kontextmenü: Abschnitt oben mit der Verbindung, die zusätzlich in
    /// ihrem Ordner bleibt; gespeichert in den eigenen Einstellungen.
    #[test]
    fn favorite_added_from_menu_shows_section() {
        let (mut app, dir, _g) = app_in("fav-add");
        let id = add_server(&mut app);
        app.shot_menu = Some(Node::Conn(id.clone()));
        settle(&mut app);
        let add = center_of(&mut app, t("Zu Favoriten hinzufügen", "Add to favorites")).expect("Menüeintrag");
        click_at(&mut app, add);
        app.shot_menu = None;
        assert!(app.is_favorite(&id) && app.is_favorite(&id.to_uppercase()), "ohne Groß/Klein");
        assert_eq!(app.db.file().unwrap().own_prefs().favorites, vec![id.clone()]);
        settle(&mut app);
        let head = center_of(&mut app, fav_label()).expect("Kopfzeile Favoriten");
        let rows = rows_y(&mut app, "Server1");
        assert_eq!(rows.len(), 2, "im Abschnitt und im Ordner");
        assert!(head.y < rows[0], "Kopfzeile über der Zeile");
        assert_eq!(app.conn(&id).unwrap().parent, ROOT_FOLDER, "bleibt in ihrem Ordner");
        // Direkt über `App::set_favorite` ebenso
        app.set_favorite(&id, false);
        assert!(!app.is_favorite(&id) && app.favorites.is_empty());
        app.set_favorite(&id, true);
        assert!(app.is_favorite(&id));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Im Abschnitt nach Name ohne Groß/Klein, nicht nach der Reihenfolge des Hinzufügens.
    #[test]
    fn favorites_sorted_by_name() {
        let (mut app, dir, _g) = app_in("fav-sort");
        let ids: Vec<String> = ["b", "A", "c"].iter().map(|n| add_named(&mut app, ROOT_FOLDER, n)).collect();
        for id in &ids {
            app.set_favorite(id, true);
        }
        let names: Vec<&str> = app.visible_favorites().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["A", "b", "c"]);
        if let Some(f) = app.folder_mut(ROOT_FOLDER) {
            f.expanded = true;
        }
        settle(&mut app);
        let ys: Vec<f32> = ["A", "b", "c"].iter().map(|n| rows_y(&mut app, n)[0]).collect();
        assert!(ys[0] < ys[1] && ys[1] < ys[2], "{ys:?}");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Im Papierkorb (selbst oder ein Ordner darüber) verschwindet der Favorit aus dem Abschnitt,
    /// bleibt aber in der Liste und ist nach dem Wiederherstellen wieder da.
    #[test]
    fn favorite_in_trash_hidden_but_kept() {
        let (mut app, dir, _g) = app_in("fav-trash");
        let id = add_server(&mut app);
        app.set_favorite(&id, true);
        app.delete_node(&Node::Conn(id.clone()));
        assert!(app.visible_favorites().is_empty() && app.is_favorite(&id));
        settle(&mut app);
        assert!(center_of(&mut app, fav_label()).is_none(), "Abschnitt weg");
        restore_node(&mut app, &Node::Conn(id.clone()));
        assert_eq!(app.visible_favorites().len(), 1, "wieder da");

        let f = Folder::new(ROOT_FOLDER, "F");
        app.save_folder(f.clone());
        let inner = add_named(&mut app, &f.id, "InF");
        app.set_favorite(&inner, true);
        assert_eq!(app.visible_favorites().len(), 2);
        let mut gone = app.folder(&f.id).cloned().unwrap();
        gone.deleted = true;
        app.save_folder(gone.clone());
        assert!(!app.conn(&inner).unwrap().deleted, "nur der Ordner im Papierkorb");
        let names: Vec<&str> = app.visible_favorites().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Server1"]);
        assert!(app.is_favorite(&inner), "bleibt in der Liste");
        gone.deleted = false;
        app.save_folder(gone);
        assert_eq!(app.visible_favorites().len(), 2);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Beim Suchen zeigt der Abschnitt nur Treffer, ohne Treffer verschwindet er.
    #[test]
    fn favorite_search_filters() {
        let (mut app, dir, _g) = app_in("fav-search");
        let id = add_server(&mut app);
        add_named(&mut app, ROOT_FOLDER, "Anderer");
        app.set_favorite(&id, true);
        app.search = "Anderer".into();
        assert!(app.visible_favorites().is_empty());
        settle(&mut app);
        assert!(center_of(&mut app, fav_label()).is_none(), "ohne Treffer kein Abschnitt");
        assert_eq!(rows_y(&mut app, "Anderer").len(), 1, "Treffer im Baum");
        app.search = "server".into();
        assert_eq!(app.visible_favorites().len(), 1);
        settle(&mut app);
        assert!(center_of(&mut app, fav_label()).is_some());
        assert_eq!(rows_y(&mut app, "Server1").len(), 2);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Das Kontextmenü bietet je nach Stand Hinzufügen oder Entfernen an.
    #[test]
    fn favorite_menu_label_toggles() {
        let (mut app, dir, _g) = app_in("fav-menu");
        let id = add_server(&mut app);
        let (add, remove) = (t("Zu Favoriten hinzufügen", "Add to favorites"), t("Aus Favoriten entfernen", "Remove from favorites"));
        app.shot_menu = Some(Node::Conn(id.clone()));
        settle(&mut app);
        assert!(center_of(&mut app, add).is_some() && center_of(&mut app, remove).is_none());
        app.set_favorite(&id, true);
        settle(&mut app);
        assert!(center_of(&mut app, add).is_none());
        let p = center_of(&mut app, remove).expect("Entfernen");
        assert_eq!(disabled(&mut app, remove), Some(false));
        click_at(&mut app, p);
        assert!(!app.is_favorite(&id), "entfernt");
        settle(&mut app);
        assert!(center_of(&mut app, add).is_some());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Doppelklick auf die Kopfzeile klappt den Abschnitt zu (nur die Kopfzeile bleibt) und
    /// wieder auf; der Zustand liegt lokal unter `FAV_COLLAPSED`.
    #[test]
    fn favorites_collapse_is_local() {
        let (mut app, dir, _g) = app_in("fav-collapse");
        let id = add_server(&mut app);
        app.set_favorite(&id, true);
        settle(&mut app);
        assert!(!app.db.local_flag(crate::app::FAV_COLLAPSED), "ab Werk offen");
        let head = center_of(&mut app, fav_label()).expect("Kopfzeile");
        click_at(&mut app, head);
        click_at(&mut app, head);
        assert!(app.db.local_flag(crate::app::FAV_COLLAPSED), "zugeklappt gemerkt");
        settle(&mut app);
        assert!(center_of(&mut app, fav_label()).is_some(), "Kopfzeile bleibt");
        assert_eq!(rows_y(&mut app, "Server1").len(), 1, "nur noch im Ordner");
        app.reload_all();
        settle(&mut app);
        assert_eq!(rows_y(&mut app, "Server1").len(), 1, "bleibt nach dem Neuladen zu");
        click_at(&mut app, head);
        click_at(&mut app, head);
        assert!(!app.db.local_flag(crate::app::FAV_COLLAPSED));
        settle(&mut app);
        assert_eq!(rows_y(&mut app, "Server1").len(), 2);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Klick im Abschnitt wählt die Verbindung dort aus (`selected_fav`), Klick im Ordner dort.
    #[test]
    fn selecting_favorite_highlights_only_that_row() {
        let (mut app, dir, _g) = app_in("fav-select");
        let id = add_server(&mut app);
        app.set_favorite(&id, true);
        settle(&mut app);
        let mut rows = bounds_with_label(&mut app, "Server1");
        rows.sort_by(|a, b| a.top().total_cmp(&b.top()));
        assert_eq!(rows.len(), 2);
        click_at(&mut app, rows[0].center());
        assert_eq!(app.selected, Some(Node::Conn(id.clone())));
        assert!(app.selected_fav, "Auswahl im Abschnitt");
        settle(&mut app);
        click_at(&mut app, rows[1].center());
        assert_eq!(app.selected, Some(Node::Conn(id.clone())));
        assert!(!app.selected_fav, "Auswahl im Ordner");
        // Ist die Zeile im Abschnitt nicht zu sehen, gilt die Auswahl der Zeile im Ordner
        app.selected_fav = true;
        app.set_favorite(&id, false);
        settle(&mut app);
        assert!(!app.selected_fav);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Strg+Pfeil auf einer Favoritenzeile tut nichts (der Abschnitt ist nach Namen sortiert,
    /// sichtbar änderte sich nichts); auf derselben Verbindung im Ordner sortiert es.
    #[test]
    fn ctrl_arrow_ignored_in_favorites() {
        let (mut app, dir, _g) = app_in("fav-ctrlarrow");
        let id = add_server(&mut app);
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "Server2".into();
        app.save_conn(c);
        app.set_cfg("TreeSortingMode", "ManualSorting");
        app.set_favorite(&id, true);
        settle(&mut app);
        let order = |app: &App| -> Vec<(String, i64)> {
            let mut v: Vec<(String, i64)> = app.conns.iter().map(|c| (c.name.clone(), c.sorting)).collect();
            v.sort();
            v
        };
        let ctrl_down = |app: &mut App| {
            let ctx = app.ctx.clone();
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))),
                events: vec![egui::Event::ModifiersChanged(egui::Modifiers::CTRL), key(egui::Key::ArrowDown, egui::Modifiers::CTRL)],
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| super::ui(app, ui)).textures_delta.clear();
        };
        let before = order(&app);
        app.tree_focus = true;
        app.selected = Some(Node::Conn(id.clone()));
        app.selected_fav = true;
        ctrl_down(&mut app);
        settle(&mut app);
        assert!(app.selected_fav, "Auswahl bleibt im Abschnitt");
        assert_eq!(order(&app), before, "aus dem Favoritenabschnitt sortiert");
        assert_eq!(dialog_count(&app), 0);
        // Gegenprobe: dieselbe Verbindung im Ordner ausgewählt
        app.selected_fav = false;
        app.tree_focus = true;
        ctrl_down(&mut app);
        settle(&mut app);
        assert_ne!(order(&app), before, "Strg+Runter im Ordner sortiert nicht");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- Ansicht > Favoriten und Persönlicher Bereich ----------------------------

    /// Oberkanten der Baumeinträge mit dieser Beschriftung, von oben nach unten (nicht der
    /// gleichnamige Bereich "Verbindungen" für Bildschirmleser).
    fn tree_items_y(app: &mut App, label: &str) -> Vec<f32> {
        let ctx = app.ctx.clone();
        ctx.enable_accesskit();
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| super::ui(app, ui));
        out.textures_delta.clear();
        let Some(upd) = out.platform_output.accesskit_update else { return Vec::new() };
        let mut v: Vec<f32> = upd
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == egui::Role::TreeItem && n.label() == Some(label))
            .filter_map(|(_, n)| n.bounds())
            .filter(|b| b.x1 - b.x0 > 1.0)
            .map(|b| b.y0 as f32)
            .collect();
        v.sort_by(|a, b| a.total_cmp(b));
        v
    }

    /// Demo als Administrator (mit persönlichem Bereich), eine Team-Verbindung als Favorit,
    /// Team-Baum und Bereich zugeklappt. Rückgabe: Name des Bereichs, der Wurzel, des Favoriten.
    fn sections_app(tag: &str) -> (std::sync::MutexGuard<'static, ()>, App, String, String, String) {
        let (g, mut app) = crate::testutil::demo_app(tag, None);
        let area = app.personal.clone().expect("Demo: Bereich des Administrators");
        let team = app.conns.iter().find(|c| !c.deleted && !app.in_personal(&c.parent)).cloned().expect("Demo: Team-Verbindung");
        app.set_favorite(&team.id, true);
        for id in [ROOT_FOLDER.to_string(), area.clone()] {
            if let Some(f) = app.folder_mut(&id) {
                f.expanded = false;
            }
        }
        let names = (app.folder(&area).unwrap().name.clone(), app.folder(ROOT_FOLDER).unwrap().name.clone(), team.name.clone());
        (g, app, names.0, names.1, names.2)
    }

    /// Kopfzeilen der Abschnitte von oben nach unten: "F" Favoriten, "P" Persönlich, "V" Verbindungen.
    fn section_order(app: &mut App, personal: &str, root: &str) -> Vec<&'static str> {
        settle(app);
        let mut v: Vec<(f32, &'static str)> = Vec::new();
        for (label, tag) in [(fav_label(), "F"), (personal, "P"), ("RustDesk", "R"), (crate::remotehelp::title(), "H"), (root, "V")] {
            if let Some(y) = tree_items_y(app, label).first() {
                v.push((*y, tag));
            }
        }
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        v.into_iter().map(|(_, s)| s).collect()
    }

    /// Ohne Einstellungen: Favoriten, Persönlich, Verbindungen.
    #[test]
    fn sections_default_order() {
        let (_g, mut app, personal, root, _) = sections_app("sect-default");
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "P", "V"]);
    }

    /// Favoriten unten: Persönlich, Verbindungen, Favoriten.
    #[test]
    fn favorites_below_connections() {
        let (_g, mut app, personal, root, _) = sections_app("sect-favbottom");
        app.set_cfg("FavoritesPosition", "Bottom");
        assert_eq!(section_order(&mut app, &personal, &root), ["P", "V", "F"]);
        // Nur der persönliche Bereich unten: Favoriten, Verbindungen, Persönlich
        app.set_cfg("FavoritesPosition", "Top");
        app.set_cfg("PersonalPosition", "Bottom");
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "V", "P"]);
    }

    /// Abschnitt RustDesk: nach dem persönlichen Bereich, oben oder unten, ausblendbar; Suche und
    /// Auswahl greifen, Entf auf einem Gerät löscht nichts.
    #[test]
    fn rustdesk_section() {
        let (_g, mut app, personal, root, team) = sections_app("sect-rustdesk");
        crate::rustdesk::demo(&mut app);
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "P", "R", "V"]);
        app.set_cfg("RustDeskPosition", "Bottom");
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "P", "V", "R"]);
        app.set_cfg_bool("ShowRustDesk", false);
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "P", "V"]);
        app.set_cfg_bool("ShowRustDesk", true);
        app.set_cfg("RustDeskPosition", "Top");
        // Nur das aufgeklappte Adressbuch zeigt seine Geräte
        assert_eq!((tree_items_y(&mut app, "Empfang").len(), tree_items_y(&mut app, "PC-WS-01").len()), (1, 0));
        // Suche: Treffer mit Adressbuch, auch aus zugeklappten; ohne Treffer kein Abschnitt
        app.search = "ws-01".into();
        assert_eq!((tree_items_y(&mut app, "PC-WS-01").len(), tree_items_y(&mut app, "Werkstatt").len(), tree_items_y(&mut app, "Empfang").len()), (1, 1, 0));
        app.search = "111 222 334".into();
        assert_eq!(tree_items_y(&mut app, "Empfang").len(), 1);
        app.search = team.clone();
        assert!(!section_order(&mut app, &personal, &root).contains(&"R"));
        assert!(app.rustdesk.selected.is_none(), "unsichtbar heißt nicht mehr markiert");
        app.search.clear();
        app.rustdesk.selected = Some(("s".into(), "111222334".into()));
        // Entf, F2 und Einfügen wirken auf ein markiertes Gerät nicht
        settle(&mut app);
        assert!(app.rustdesk.selected.is_some() && app.selected.is_none());
        let n = app.conns.len();
        for key in [egui::Key::Delete, egui::Key::F2] {
            app.tree_focus = true;
            frame(&mut app, vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        }
        app.tree_focus = true;
        app.clipboard_conn = app.conns.first().map(|c| c.id.clone());
        frame(&mut app, vec![egui::Event::Paste("x".into())]);
        assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty() && app.rename.is_none() && app.conns.len() == n);
        // Eine Auswahl im übrigen Baum hebt die des Geräts auf
        app.selected = Some(Node::Folder(ROOT_FOLDER.to_string()));
        settle(&mut app);
        assert!(app.rustdesk.selected.is_none());
    }

    /// Abschnitt Remotehilfe: steht nach RustDesk, Benutzer vor dem PC-Namen, Enter und Doppelklick
    /// verbinden nur ihn, Entf und F2 wirken nicht, höchstens eins von beiden ist markiert.
    #[test]
    fn remotehelp_section() {
        let (_g, mut app, personal, root, _) = sections_app("sect-remotehilfe");
        crate::rustdesk::demo(&mut app);
        crate::remotehelp::demo(&mut app);
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "P", "R", "H", "V"]);
        app.set_cfg("RemoteHelpPosition", "Bottom");
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "P", "R", "V", "H"]);
        assert_eq!((tree_items_y(&mut app, "max.mustermann@NB-1002").len(), tree_items_y(&mut app, "NB-1003").len(), tree_items_y(&mut app, "PC-0007").len()), (1, 1, 0));
        app.search = "empfang".into();
        assert_eq!((tree_items_y(&mut app, "PC-0007").len(), tree_items_y(&mut app, "NB-1003").len()), (1, 0));
        app.search.clear();
        let click = |app: &mut App, label: &str| {
            let pos = center_of(app, label).unwrap_or_else(|| panic!("{label} fehlt"));
            frame(app, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(app, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
            }
            settle(app);
        };
        app.rustdesk.selected = Some(("s".into(), "111222334".into()));
        click(&mut app, "NB-1003");
        assert_eq!((app.remotehelp.selected.as_deref(), app.rustdesk.selected.is_some()), (Some("NB-1003"), false));
        let n = app.conns.len();
        for key in [egui::Key::Delete, egui::Key::F2] {
            app.tree_focus = true;
            frame(&mut app, vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        }
        assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty() && app.rename.is_none() && app.conns.len() == n);
        click(&mut app, "Empfang");
        assert!(app.remotehelp.selected.is_none() && app.rustdesk.selected.is_some());
        app.remotehelp.selected = Some("NB-1003".into());
        app.selected = Some(Node::Folder(ROOT_FOLDER.to_string()));
        settle(&mut app);
        assert!(app.remotehelp.selected.is_none());
    }

    /// Ein Gerät der Geräteliste auf ein Adressbuch ziehen fragt nach; auf ein nur lesbares sagt es
    /// warum nicht; daneben, auf sich selbst und aus einem Adressbuch heraus passiert nichts.
    #[test]
    fn rustdesk_drag_to_book() {
        let (_g, mut app, ..) = sections_app("sect-rustdesk-drag");
        crate::rustdesk::demo(&mut app);
        app.set_cfg_bool("RestoreFolderState", false);
        settle(&mut app);
        let list = center_of(&mut app, t("Geräteliste", "Device list")).unwrap();
        let click = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let drag = |app: &mut App, from: egui::Pos2, to: egui::Pos2| {
            app.dialogs.clear();
            app.new_dialogs.clear();
            frame(app, vec![egui::Event::PointerMoved(from)]);
            frame(app, vec![click(from, true)]);
            for k in 1..=4 {
                frame(app, vec![egui::Event::PointerMoved(from + (to - from) * (k as f32 / 4.0))]);
            }
            frame(app, Vec::new());
            frame(app, vec![click(to, false)]);
            settle(app);
            // Rückfrage oder nur Meldung, und was darin steht
            app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).filter_map(|d| d.as_any()?.downcast_mut::<crate::app::MsgBox>().map(|m| (m.yes_no, m.text.clone()))).collect::<Vec<_>>()
        };
        let one = |v: Vec<(bool, String)>, yes_no: bool, has: &str| assert!(v.len() == 1 && v[0].0 == yes_no && v[0].1.contains(has), "{v:?}");
        // Aufklappen per Doppelklick
        frame(&mut app, vec![egui::Event::PointerMoved(list)]);
        for _ in 0..2 {
            frame(&mut app, vec![click(list, true)]);
            frame(&mut app, vec![click(list, false)]);
        }
        settle(&mut app);
        let at = |app: &mut App, l: &str| center_of(app, l).unwrap_or_else(|| panic!("{l} fehlt"));
        let (dev, book, ro, inside) = (at(&mut app, "NB-NEU-07"), at(&mut app, "Clients"), at(&mut app, "Werkstatt"), at(&mut app, "Empfang"));
        one(drag(&mut app, dev, book), true, "Clients");
        // Auch auf ein Gerät im aufgeklappten Adressbuch
        one(drag(&mut app, dev, inside), true, "Clients");
        one(drag(&mut app, dev, ro), false, "Werkstatt");
        assert!(drag(&mut app, dev, list).is_empty());
        assert!(drag(&mut app, dev, dev + vec2(400.0, 0.0)).is_empty());
        assert!(drag(&mut app, inside, book).is_empty(), "aus einem Adressbuch wird nicht gezogen");
        assert_eq!(app.conns.iter().filter(|c| c.deleted).count(), 0);
    }

    /// Drückt auf `from`, zieht nach `to`; losgelassen wird erst mit `drop_at`.
    fn drag_from(app: &mut App, from: egui::Pos2, to: egui::Pos2) {
        frame(app, vec![egui::Event::PointerMoved(from)]);
        frame(app, vec![egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }]);
        for k in 1..=4 {
            frame(app, vec![egui::Event::PointerMoved(from + (to - from) * (k as f32 / 4.0))]);
        }
        frame(app, Vec::new());
    }

    fn drop_at(app: &mut App, pos: egui::Pos2) {
        frame(app, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]);
        settle(app);
    }

    /// Jeder der fünf Abschnitte lässt sich an der Kopfzeile nach ganz oben und nach ganz unten ziehen, auch die
    /// Verbindungen; dabei klappt nichts um, nichts wird ausgewählt und kein Ordner verschoben.
    #[test]
    fn sections_drag_to_reorder() {
        let (_g, mut app, personal, root, _) = sections_app("sect-ziehen");
        crate::rustdesk::demo(&mut app);
        crate::remotehelp::demo(&mut app);
        (app.rustdesk.collapsed, app.remotehelp.collapsed) = (true, true);
        app.set_cfg("PersonalPosition", "Bottom");
        let names = [("F", fav_label().to_string()), ("P", personal.clone()), ("R", "RustDesk".to_string()), ("H", crate::remotehelp::title().to_string()), ("V", root.clone())];
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "R", "H", "V", "P"], "alte Schalter");
        let parents = |app: &App| app.folders.iter().map(|f| (f.id.clone(), f.parent.clone(), f.expanded)).collect::<Vec<_>>();
        let (before, fav) = (parents(&app), app.fav_collapsed);
        for (tag, name) in &names {
            for up in [true, false] {
                let was = section_order(&mut app, &personal, &root);
                let edge = names.iter().find(|n| n.0 == *(if up { was.first() } else { was.last() }).unwrap()).unwrap().1.clone();
                let (from, to) = (center_of(&mut app, name).unwrap(), center_of(&mut app, &edge).unwrap() + vec2(0.0, if up { -8.0 } else { 40.0 }));
                drag_from(&mut app, from, to);
                assert!(app.sections.drag.is_some() && app.tree_drag.is_none(), "{tag}");
                drop_at(&mut app, to);
                assert!(app.sections.drag.is_none());
                let mut want: Vec<&str> = was.iter().copied().filter(|x| x != tag).collect();
                want.insert(if up { 0 } else { 4 }, tag);
                assert_eq!(section_order(&mut app, &personal, &root), want, "{tag} {up}");
            }
        }
        assert_eq!((parents(&app), app.fav_collapsed, app.selected.is_none()), (before, fav, true));
        assert!(app.rustdesk.collapsed && app.remotehelp.collapsed && app.dialogs.is_empty() && app.new_dialogs.is_empty());
        assert_eq!(app.db_reg.ui.get(sections::ORDER_KEY).map(String::as_str), Some("Favorites,Personal,RustDesk,RemoteHelp,Connections"), "steht in databases.json");
    }

    /// Esc, die alte Stelle und Loslassen neben dem Baum ändern nichts.
    #[test]
    fn sections_drag_cancel() {
        let (_g, mut app, personal, root, _) = sections_app("sect-abbruch");
        let was = section_order(&mut app, &personal, &root);
        let (fav, conns) = (center_of(&mut app, fav_label()).unwrap(), center_of(&mut app, &root).unwrap());
        let below = conns + vec2(0.0, 60.0);
        drag_from(&mut app, fav, below);
        assert!(app.sections.drag.is_some());
        frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert!(app.sections.drag.is_none());
        drop_at(&mut app, below);
        assert_eq!(section_order(&mut app, &personal, &root), was, "Esc");
        for to in [fav + vec2(8.0, 8.0), pos2(1000.0, conns.y + 60.0)] {
            drag_from(&mut app, fav, to);
            drop_at(&mut app, to);
            assert_eq!(section_order(&mut app, &personal, &root), was, "{to:?}");
        }
        assert_eq!(app.cfg_str(sections::ORDER_KEY), "", "nichts geschrieben");
        drag_from(&mut app, fav, below);
        drop_at(&mut app, below);
        assert_eq!(section_order(&mut app, &personal, &root), ["P", "V", "F"], "Gegenprobe");
    }

    /// Lange aufgeklappte Abschnitte: am unteren Rand läuft der Baum mit, bis die Lücke am Ende im Bild ist. Vorher gibt es
    /// keine Linie, und Loslassen ändert nichts.
    #[test]
    fn sections_drag_scrolls() {
        let (_g, mut app, personal, ..) = sections_app("sect-lang");
        let one = app.conns.iter().find(|c| !c.deleted && !app.in_personal(&c.parent)).cloned().unwrap();
        for i in 0..60 {
            app.conns.push(Connection { id: format!("lang-{i}"), parent: ROOT_FOLDER.into(), name: format!("Lang {i:02}"), ..one.clone() });
        }
        app.set_cfg(sections::ORDER_KEY, "Favorites,Connections,Personal");
        app.folder_mut(ROOT_FOLDER).unwrap().expanded = true;
        settle(&mut app);
        assert_eq!(app.sections.shown, [Section::Favorites, Section::Team, Section::Personal]);
        assert!(tree_items_y(&mut app, &personal).first().is_none_or(|y| *y > 780.0), "der Baum muss länger sein als das Fenster");
        let fav = center_of(&mut app, fav_label()).unwrap();
        let (middle, bottom) = (pos2(fav.x, 500.0), pos2(fav.x, 765.0));
        drag_from(&mut app, fav, middle);
        drop_at(&mut app, middle);
        assert_eq!(app.sections.shown, [Section::Favorites, Section::Team, Section::Personal], "keine Lücke im Bild");
        drag_from(&mut app, fav, bottom);
        for _ in 0..900 {
            frame(&mut app, Vec::new());
        }
        assert!(app.sections.drag.is_some(), "die Kopfzeile ist aus dem Bild, gezogen wird weiter");
        drop_at(&mut app, bottom);
        assert_eq!(app.sections.shown, [Section::Team, Section::Personal, Section::Favorites]);
    }

    /// Nach oben und Nach unten (Menü Ansicht) gehen am nächsten sichtbaren Abschnitt vorbei, am Rand und ausgeblendet ist
    /// Schluss; Zurücksetzen gilt auch gegen die alten Schalter.
    #[test]
    fn sections_step_and_reset() {
        let (_g, mut app, personal, root, _) = sections_app("sect-schritt");
        app.set_cfg("FavoritesPosition", "Bottom");
        assert_eq!(section_order(&mut app, &personal, &root), ["P", "V", "F"]);
        assert!(!sections::can_step(&app, Section::Personal, true) && !sections::can_step(&app, Section::Favorites, false));
        assert!(!sections::can_step(&app, Section::RustDesk, true) && !sections::can_step(&app, Section::RustDesk, false), "ausgeblendet");
        sections::step(&mut app, Section::Favorites, true);
        assert_eq!(section_order(&mut app, &personal, &root), ["P", "F", "V"]);
        sections::step(&mut app, Section::Personal, false);
        sections::step(&mut app, Section::Personal, false);
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "P", "V"], "ohne neues Bild gilt der alte Stand");
        sections::step(&mut app, Section::Personal, false);
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "V", "P"]);
        assert!(!sections::is_default(&app));
        sections::reset(&mut app);
        assert!(sections::is_default(&app));
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "P", "V"]);
    }

    /// Änderungsprotokoll: in Toolbar und Menü nur bei Administratoren.
    #[test]
    fn audit_button_for_admins_only() {
        for (user, want) in [(None, true), (Some("bearbeiter"), false), (Some("leser"), false)] {
            let (_g, mut app) = crate::testutil::demo_app("audit-toolbar", user);
            // Ab Werk aus: eingeschaltet zeigt er sich trotzdem nur Administratoren
            assert!(!app.cfg_bool("ToolbarAudit"), "ab Werk aus");
            app.set_cfg_bool("ToolbarAudit", true);
            settle(&mut app);
            assert_eq!(center_of(&mut app, t("Protokoll", "Changelog")).is_some(), want, "{user:?}");
        }
    }

    /// Beide unten: Verbindungen, Favoriten, Persönlich.
    #[test]
    fn both_below_connections() {
        let (_g, mut app, personal, root, _) = sections_app("sect-bothbottom");
        app.set_cfg("FavoritesPosition", "Bottom");
        app.set_cfg("PersonalPosition", "Bottom");
        assert_eq!(section_order(&mut app, &personal, &root), ["V", "F", "P"]);
        assert_eq!(app.db_reg.ui.get("PersonalPosition").map(String::as_str), Some("Bottom"), "steht in databases.json");
    }

    /// Persönlicher Bereich ausgeblendet: Abschnitt fehlt, auch bei der Suche; ein Favorit darin
    /// steht weiter unter Favoriten.
    #[test]
    fn hide_personal_keeps_favorite_inside() {
        let (_g, mut app, personal, root, _) = sections_app("sect-hidepersonal");
        let area = app.personal.clone().unwrap();
        let mine = app.conns.iter().find(|c| !c.deleted && app.in_personal(&c.parent)).cloned().expect("Demo: Verbindung im Bereich");
        app.set_favorite(&mine.id, true);
        app.set_cfg_bool("ShowPersonal", false);
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "V"]);
        let head = tree_items_y(&mut app, fav_label())[0];
        let rows = tree_items_y(&mut app, &mine.name);
        assert_eq!(rows.len(), 1, "nur im Favoritenabschnitt");
        assert!(rows[0] > head && rows[0] < tree_items_y(&mut app, &root)[0], "unter der Kopfzeile Favoriten");
        app.search = mine.name.clone();
        assert!(!section_order(&mut app, &personal, &root).contains(&"P"), "auch bei der Suche nicht");
        assert_eq!(tree_items_y(&mut app, &mine.name).len(), 1);
        // Wieder angezeigt: der Bereich ist zurück, aufgeklappt steht die Verbindung zweimal
        app.search.clear();
        app.set_cfg_bool("ShowPersonal", true);
        if let Some(f) = app.folder_mut(&area) {
            f.expanded = true;
        }
        assert_eq!(section_order(&mut app, &personal, &root), ["F", "P", "V"]);
        assert_eq!(tree_items_y(&mut app, &mine.name).len(), 2);
    }

    /// Persönlicher Bereich ausgeblendet: eine Auswahl darin gilt nicht mehr (Entf und F2 wirkten
    /// sonst auf Unsichtbares), außer sie stammt aus dem Favoritenabschnitt; eine im Team bleibt.
    #[test]
    fn hide_personal_clears_selection_inside() {
        let (_g, mut app, _, _, _) = sections_app("sect-hidesel");
        let area = app.personal.clone().unwrap();
        let mine = app.conns.iter().find(|c| !c.deleted && app.in_personal(&c.parent)).cloned().expect("Demo: Verbindung im Bereich");
        let team = app.conns.iter().find(|c| !c.deleted && !app.in_personal(&c.parent)).cloned().expect("Demo: Team-Verbindung");
        app.set_cfg_bool("ShowPersonal", false);
        for n in [Node::Conn(mine.id.clone()), Node::Folder(area.clone())] {
            app.selected = Some(n.clone());
            app.selected_fav = false;
            settle(&mut app);
            assert_eq!(app.selected, None, "{n:?}");
        }
        app.set_favorite(&mine.id, true);
        app.selected = Some(Node::Conn(mine.id.clone()));
        app.selected_fav = true;
        settle(&mut app);
        assert_eq!(app.selected, Some(Node::Conn(mine.id.clone())), "aus den Favoriten");
        assert!(app.selected_fav);
        app.selected = Some(Node::Conn(team.id.clone()));
        app.selected_fav = false;
        settle(&mut app);
        assert_eq!(app.selected, Some(Node::Conn(team.id.clone())), "im Team");
        // Angezeigt bleibt eine Auswahl im Bereich
        app.set_cfg_bool("ShowPersonal", true);
        app.selected = Some(Node::Conn(mine.id.clone()));
        app.selected_fav = false;
        settle(&mut app);
        assert_eq!(app.selected, Some(Node::Conn(mine.id.clone())));
    }

    /// Favoriten ausgeblendet: kein Abschnitt, auch nicht bei der Suche.
    #[test]
    fn hide_favorites() {
        let (_g, mut app, personal, root, fav) = sections_app("sect-hidefav");
        app.set_cfg_bool("ShowFavorites", false);
        assert_eq!(section_order(&mut app, &personal, &root), ["P", "V"]);
        assert!(tree_items_y(&mut app, &fav).is_empty(), "Team-Baum zu, Favorit nirgends");
        app.search = fav.clone();
        settle(&mut app);
        assert!(tree_items_y(&mut app, fav_label()).is_empty(), "auch bei der Suche nicht");
        assert_eq!(tree_items_y(&mut app, &fav).len(), 1, "nur der Treffer im Team-Baum");
        assert!(!app.selected_fav);
    }

    #[test]
    fn resolution_hints() {
        let plain = t("Auflösung der Sitzung am Server", "Resolution of the session on the server");
        assert_eq!(resolution_hint((1916, 987), None), plain);
        assert_eq!(resolution_hint((1916, 987), Some((1916, 987))), plain, "nichts gestreckt");
        let h = resolution_hint((1400, 1050), Some((1316, 998)));
        assert!(h.starts_with(plain) && h.contains("94 %") && h.contains("95 %"), "{h}");
    }

    /// Menüzeile: Auflösung nur beim Tab der angemeldeten RDP-Sitzung, rechts außen, abschaltbar.
    #[cfg(windows)]
    #[test]
    fn resolution_in_menu_bar() {
        let (mut app, dir, _g) = app_in("resolution");
        let mut c = crate::model::Connection::new(crate::model::ROOT_FOLDER, crate::model::Protocol::Rdp);
        c.name = "srv".into();
        c.target = "srv.invalid".into();
        app.save_conn(c);
        app.demo_rdp_resolution();
        let id = app.active_session().expect("Sitzung");
        let text = format!("{} 1916 x 987", t("Sitzungsauflösung:", "Session resolution:"));
        app.sessions.get_mut(id).unwrap().rdp.as_mut().unwrap().set_demo_resolution((1916, 987));
        for _ in 0..2 {
            frame(&mut app, Vec::new());
        }
        let p = center_of(&mut app, &text).expect("Auflösung");
        let help = center_of(&mut app, t("Hilfe", "Help")).expect("Hilfe");
        // Vorgabe ist das Menü in der Titelleiste: links neben den drei Fensterknöpfen
        let edge = 1200.0 - 3.0 * 46.0;
        assert!(p.x < edge && p.x > edge - 150.0 && (p.y - help.y).abs() < 3.0, "rechts in der Menüzeile: {p:?}");
        app.set_cfg_bool(crate::app::TITLE_KEY, false);
        for _ in 0..2 {
            frame(&mut app, Vec::new());
        }
        let p = center_of(&mut app, &text).expect("Auflösung");
        assert!(p.x > 1050.0, "gewöhnliche Titelleiste, ganz rechts: {p:?}");
        app.set_cfg_bool(crate::app::TITLE_KEY, true);
        // Gestrecktes Bild: in der Zeile steht trotzdem nur die Auflösung
        app.sessions.get_mut(id).unwrap().last_rect = Some((0, 0, 958, 500));
        assert!(app.sessions.resolution(id).unwrap().1.is_some());
        assert!(center_of(&mut app, &text).is_some());
        app.set_cfg_bool("ShowResolution", false);
        assert!(center_of(&mut app, &text).is_none(), "abgeschaltet");
        app.set_cfg_bool("ShowResolution", true);
        assert!(center_of(&mut app, &text).is_some());
        app.tabs.clear();
        assert!(center_of(&mut app, &text).is_none(), "ohne Tab nichts");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Menü Ansicht: die Untermenüs der Abschnitte nach dem Infobereich, je mit Anzeigen und der Reihenfolge.
    #[test]
    fn view_menu_has_section_entries() {
        let labels = view_menu_labels();
        let pos = |name: &str| labels.iter().position(|(l, _)| l == name);
        let info = pos(t("Infobereich", "Info area")).expect("Infobereich");
        let items = [t("Anzeigen", "Show"), t("Nach oben", "Move up"), t("Nach unten", "Move down"), t("Reihenfolge zurücksetzen", "Reset order")];
        for (i, name) in [t("Favoriten", "Favorites"), t("Persönlicher Bereich", "Personal area"), "RustDesk", crate::remotehelp::title()].into_iter().enumerate() {
            let p = pos(name).unwrap_or_else(|| panic!("{name} fehlt: {labels:?}"));
            assert_eq!(p, info + 1 + i, "{name} nach dem Infobereich");
            assert_eq!(labels[p].1, items.map(str::to_string).to_vec(), "{name}");
        }
        for k in [sections::ORDER_KEY, "ShowFavorites", "FavoritesPosition", "ShowPersonal", "PersonalPosition", "ShowRustDesk", "RustDeskPosition", "ShowRemoteHelp", "RemoteHelpPosition"] {
            assert!(crate::dbreg::GLOBAL_KEYS.contains(&k), "{k} fehlt in GLOBAL_KEYS");
            assert!(crate::defaults::APP_DEFAULTS.iter().any(|(d, _)| *d == k), "{k} ohne Standard");
        }
    }

    /// Umbenennen im Baum endet mit Enter, Esc und einem Klick daneben; Esc verwirft.
    #[test]
    fn rename_finishes() {
        let mut got = Vec::new();
        for how in ["Enter", "Escape", "Klick"] {
            let (mut app, dir, _g) = app_in("rename");
            let id = add_server(&mut app);
            app.selected = Some(Node::Conn(id.clone()));
            for _ in 0..3 {
                frame(&mut app, Vec::new());
            }
            let row = center_of(&mut app, "Server1").expect("Zeile");
            click_at(&mut app, row);
            frame(&mut app, vec![key(egui::Key::F2, egui::Modifiers::NONE)]);
            for _ in 0..3 {
                frame(&mut app, Vec::new());
            }
            assert!(app.rename.is_some(), "{how}: F2 wirkt nicht");
            match how {
                "Enter" => frame(&mut app, vec![enter()]),
                "Escape" => frame(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]),
                _ => click_at(&mut app, pos2(800.0, 500.0)),
            }
            for _ in 0..5 {
                frame(&mut app, Vec::new());
            }
            if app.rename.is_some() {
                got.push(how);
            }
            assert!(app.tabs.is_empty(), "{how}: verbindet nicht nebenbei");
            drop(app);
            let _ = std::fs::remove_dir_all(&dir);
        }
        assert!(got.is_empty(), "Umbenennen bleibt offen nach: {got:?}");
    }

    /// Pfeiltasten wandern durch die sichtbaren Zeilen, links klappt zu und geht zum Ordner darüber.
    #[test]
    fn arrow_keys_walk_the_tree() {
        let (mut app, dir, _g) = app_in("tree-nav");
        let f = Folder::new(ROOT_FOLDER, "Ordner1");
        let fid = f.id.clone();
        assert!(app.save_folder(f));
        let id = add_server(&mut app);
        let mut c = Connection::new(&fid, Protocol::Rdp);
        c.name = "Darin".into();
        c.target = "darin.example.invalid".into();
        let inner = c.id.clone();
        assert!(app.save_conn(c));
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        let row = center_of(&mut app, "Server1").expect("Zeile");
        click_at(&mut app, row);
        assert!(app.selected == Some(Node::Conn(id)));
        let press = |app: &mut App, k| {
            frame(app, vec![key(k, egui::Modifiers::NONE)]);
            frame(app, Vec::new());
        };
        press(&mut app, egui::Key::Home);
        press(&mut app, egui::Key::ArrowDown);
        assert!(app.selected == Some(Node::Folder(fid.clone())));
        press(&mut app, egui::Key::ArrowRight);
        assert!(app.folder(&fid).unwrap().expanded);
        press(&mut app, egui::Key::ArrowRight);
        assert!(app.selected == Some(Node::Conn(inner)));
        press(&mut app, egui::Key::ArrowLeft);
        assert!(app.selected == Some(Node::Folder(fid.clone())));
        press(&mut app, egui::Key::ArrowLeft);
        assert!(!app.folder(&fid).unwrap().expanded);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dialog mit Liste und "Speichern", zählt die Klicks darauf
    struct SaveDlg(std::rc::Rc<std::cell::Cell<u32>>);

    impl crate::app::DialogView for SaveDlg {
        fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
            let mut open = true;
            let win = egui::Window::new("Probe").id(egui::Id::unique("save_probe")).default_pos(pos2(500.0, 300.0));
            crate::ui_util::titled(ctx, win, Glyph::Info, "Probe", Some(&mut open), |ui| {
                ui.menu_button("Liste", |ui| ui.label("Eintrag"));
                if crate::ui_util::icon_button(ui, Glyph::Save, t("Speichern", "Save"), true).clicked() {
                    self.0.set(self.0.get() + 1);
                }
            });
            open
        }
    }

    /// Esc und Strg+S gelten nur dem obersten Dialog; ist darin eine Liste offen, schließt Esc zuerst sie.
    #[test]
    fn dialog_keys_reach_only_the_top_one() {
        let (mut app, dir, _g) = app_in("dialog-keys");
        let saved = std::rc::Rc::new(std::cell::Cell::new(0));
        let esc = || vec![key(egui::Key::Escape, egui::Modifiers::NONE)];
        let save = || vec![key(egui::Key::S, egui::Modifiers::CTRL)];
        let idle = |app: &mut App| (0..3).for_each(|_| frame_with_dialogs(app, Vec::new()));
        app.open_dialog(Box::new(SaveDlg(saved.clone())));
        idle(&mut app);
        frame_with_dialogs(&mut app, save());
        assert_eq!((saved.get(), dialog_count(&app)), (1, 1));
        app.error("Titel", "Text");
        idle(&mut app);
        frame_with_dialogs(&mut app, save());
        assert_eq!(saved.get(), 1, "Strg+S hinter der Meldung");
        frame_with_dialogs(&mut app, esc());
        assert_eq!(dialog_count(&app), 1, "Esc schließt nur die Meldung");
        idle(&mut app);
        let list = center_with_dialogs(&mut app, "Liste").expect("Liste");
        for pressed in [true, false] {
            let button = egui::Event::PointerButton { pos: list, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            frame_with_dialogs(&mut app, vec![egui::Event::PointerMoved(list), button]);
        }
        idle(&mut app);
        assert!(egui::Popup::is_any_open(&app.ctx), "Liste offen");
        frame_with_dialogs(&mut app, esc());
        assert!(!egui::Popup::is_any_open(&app.ctx) && dialog_count(&app) == 1, "Esc schließt zuerst die Liste");
        idle(&mut app);
        frame_with_dialogs(&mut app, esc());
        assert_eq!(dialog_count(&app), 0);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Hinter einem offenen Dialog öffnet ein Klick in die Toolbar keinen zweiten; ist er zu, geht es wieder.
    #[test]
    fn toolbar_is_blocked_behind_dialog() {
        let (mut app, dir, _g) = app_in("dialog-block");
        (0..3).for_each(|_| frame_with_dialogs(&mut app, Vec::new()));
        let options = bounds_with_label(&mut app, t("Einstellungen", "Settings")).into_iter().find(|r| r.top() < 120.0).expect("Toolbar").center();
        let click = |app: &mut App| {
            for pressed in [true, false] {
                let button = egui::Event::PointerButton { pos: options, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
                frame_with_dialogs(app, vec![egui::Event::PointerMoved(options), button]);
            }
            (0..3).for_each(|_| frame_with_dialogs(app, Vec::new()));
        };
        app.error("Titel", "Text");
        (0..3).for_each(|_| frame_with_dialogs(&mut app, Vec::new()));
        click(&mut app);
        assert_eq!(dialog_count(&app), 1, "Klick hinter der Meldung");
        frame_with_dialogs(&mut app, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert_eq!(dialog_count(&app), 0);
        (0..3).for_each(|_| frame_with_dialogs(&mut app, Vec::new()));
        click(&mut app);
        assert_eq!(dialog_count(&app), 1, "Einstellungen offen");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Strg+Tab geht reihum durch die Tabs, Strg+F4 und Strg+W schließen den aktiven.
    #[test]
    fn keys_switch_and_close_tabs() {
        let (mut app, dir, _g) = app_in("tab-keys");
        for _ in 0..3 {
            app.tabs.push(Tab::View(Box::new(crate::tabs::overview::OverviewTab::default())));
        }
        app.active_tab = 2;
        frame(&mut app, Vec::new());
        frame(&mut app, vec![key(egui::Key::Tab, egui::Modifiers::CTRL)]);
        assert_eq!(app.active_tab, 0);
        frame(&mut app, vec![key(egui::Key::Tab, egui::Modifiers::CTRL | egui::Modifiers::SHIFT)]);
        assert_eq!(app.active_tab, 2);
        frame(&mut app, vec![key(egui::Key::F4, egui::Modifiers::CTRL)]);
        assert_eq!((app.tabs.len(), app.active_tab), (2, 1));
        frame(&mut app, vec![key(egui::Key::W, egui::Modifiers::CTRL)]);
        assert_eq!((app.tabs.len(), app.active_tab), (1, 0));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reicht die Breite nicht, bricht die Toolbar um statt Knöpfe rechts abzuschneiden.
    #[test]
    fn toolbar_wraps() {
        let (mut app, dir, _g) = app_in("tb-wrap");
        for k in TOOLBAR_KEYS {
            app.set_cfg_bool(k, true);
        }
        for _ in 0..4 {
            frame(&mut app, Vec::new());
        }
        let all: Vec<Rect> = ["Neue Verbindung", "Einstellungen", "Screenshot"].iter().flat_map(|l| bounds_with_label(&mut app, l)).filter(|r| r.top() < 120.0).collect();
        let right = app.ctx.content_rect().right();
        assert!(all.len() == 3 && all.iter().all(|r| r.right() <= right), "{right}: {all:?}");
        assert!(all[2].top() > all[0].bottom(), "zweite Zeile: {all:?}");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// Baum an einer Datenbank auf dem Server: das Speichern läuft im Hintergrund.
    mod at_server {
        use super::*;
        use crate::saving::tests::{hold, messages, online, pump_until};
        use crate::store::Store;
        use crate::testutil::{settle, TestServer};
        use std::time::{Duration, Instant};

        /// Zwei Verbindungen und ein Ordner, schon am Server.
        fn filled() -> (App, TestServer, std::sync::MutexGuard<'static, ()>, [String; 2], String) {
            let (mut app, srv, g) = online();
            let f = Folder::new(ROOT_FOLDER, "Ordner");
            app.save_folder(f.clone());
            let a = add_named(&mut app, ROOT_FOLDER, "A");
            let b = add_named(&mut app, ROOT_FOLDER, "B");
            app.set_cfg("TreeSortingMode", "ManualSorting");
            app.flush_account();
            (app, srv, g, [a, b], f.id)
        }

        fn name(app: &App, id: &str) -> String {
            app.conn(id).map(|c| c.name.clone()).unwrap_or_default()
        }

        /// Kein Klick wartet auf den Server, und alles kommt in der Reihenfolge der Klicks an.
        #[test]
        fn tree_actions_do_not_block() {
            let (mut app, srv, _g, [a, b], f) = filled();
            let go = hold(&app, false);
            let t0 = Instant::now();
            rename_node(&mut app, &Node::Conn(a.clone()), "A neu");
            move_in_order(&mut app, &Node::Conn(b.clone()), true);
            move_node(&mut app, Node::Conn(a.clone()), &f);
            delete_now(&mut app, &Node::Conn(b.clone()));
            app.set_favorite(&a, true);
            app.pump_saves();
            assert!(t0.elapsed() < Duration::from_millis(500), "{:?}", t0.elapsed());
            assert_eq!(name(&app, &a), "A", "noch nicht gesperrt");
            drop(go);
            settle(&mut app);
            assert!(messages(&mut app).is_empty());
            let at = srv.other_pc().load_connections();
            let get = |id: &str| at.iter().find(|c| same_id(&c.id, id)).unwrap();
            assert_eq!((get(&a).name.as_str(), get(&a).parent.as_str()), ("A neu", f.as_str()));
            assert!(get(&b).deleted && !get(&a).deleted);
            assert!(app.is_favorite(&a) && app.folder(&f).unwrap().expanded);
        }

        /// Zwischen Klick und Sperre ändert ein anderer PC dieselbe Verbindung: beides bleibt.
        #[test]
        fn rename_keeps_foreign_change() {
            let (mut app, srv, _g, [a, _], _) = filled();
            let other = srv.other_pc();
            let go = hold(&app, false);
            rename_node(&mut app, &Node::Conn(a.clone()), "Von hier");
            app.pump_saves();
            let mut c = other.load_connections().into_iter().find(|c| same_id(&c.id, &a)).unwrap();
            c.target = "10.9.8.7".into();
            other.save_connection(&c).unwrap();
            drop(go);
            settle(&mut app);
            let c = app.conn(&a).unwrap();
            assert_eq!((c.name.as_str(), c.target.as_str()), ("Von hier", "10.9.8.7"));
            assert!(messages(&mut app).is_empty());
        }

        /// Ziel inzwischen im Papierkorb, Eintrag inzwischen endgültig weg: Meldung, nichts geändert.
        #[test]
        fn place_gone_meanwhile() {
            let (mut app, srv, _g, [a, _], f) = filled();
            let other = srv.other_pc();
            let go = hold(&app, false);
            move_node(&mut app, Node::Conn(a.clone()), &f);
            app.pump_saves();
            let mut folder = other.load_folders().into_iter().find(|x| same_id(&x.id, &f)).unwrap();
            folder.deleted = true;
            other.save_folder(&folder).unwrap();
            drop(go);
            settle(&mut app);
            assert_eq!(app.conn(&a).unwrap().parent, ROOT_FOLDER);
            assert_eq!(messages(&mut app), [t("Der Zielordner liegt im Papierkorb.", "The target folder is in the recycle bin.")]);
        }

        #[test]
        fn renamed_entry_gone_meanwhile() {
            let (mut app, srv, _g, [a, _], _) = filled();
            let other = srv.other_pc();
            let go = hold(&app, false);
            rename_node(&mut app, &Node::Conn(a.clone()), "Zu spät");
            app.pump_saves();
            other.delete_connection_hard(&a).unwrap();
            drop(go);
            settle(&mut app);
            assert_eq!(messages(&mut app), [crate::dbfile::merge::gone_text()]);
            assert!(app.conn(&a).is_none());
        }

        /// Während der Klick wartet, macht ein Administrator das Konto zum Leser: Meldung, nichts
        /// geändert, am Server nicht und in der Ansicht nicht.
        #[test]
        fn right_revoked_while_waiting() {
            use crate::dbfile::file::{AccountState, Required, Role};
            use crate::store::FileOps;
            let (mut app, srv, _g, [a, _], _) = filled();
            app.db.file().unwrap().add_user("max", "Max", Role::Editor, Required::default(), "start-pw-1").unwrap();
            app.close_db();
            app.open_server_entry(0);
            let l = app.login.as_mut().unwrap();
            l.user = "max".into();
            l.password = "start-pw-1".into();
            app.login_submit_blocking();
            assert!(app.db_ready() && app.can_edit());
            settle(&mut app);
            app.dialogs.clear();
            app.new_dialogs.clear();
            let admin = srv.other_pc();
            let go = hold(&app, false);
            rename_node(&mut app, &Node::Conn(a.clone()), "Darf nicht mehr");
            app.pump_saves();
            let max = FileOps::users(&admin).into_iter().find(|u| u.username == "max").unwrap();
            FileOps::update_user(&admin, &max.id, "Max", Role::Reader, AccountState::Active, Required::default()).unwrap();
            drop(go);
            settle(&mut app);
            assert_eq!(name(&app, &a), "A");
            assert!(!app.can_edit());
            assert_eq!(messages(&mut app), [crate::dbfile::rings::read_only()]);
            assert_eq!(srv.other_pc().load_connections().iter().find(|c| same_id(&c.id, &a)).unwrap().name, "A");
        }

        /// Seit der Rückfrage kam etwas in den Ordner: nichts gelöscht, neue Rückfrage.
        #[test]
        fn folder_with_new_entry_asks_again() {
            let (mut app, srv, _g, _, f) = filled();
            let other = srv.other_pc();
            let go = hold(&app, false);
            delete_now(&mut app, &Node::Folder(f.clone()));
            app.pump_saves();
            let mut c = Connection::new(&f, Protocol::Rdp);
            c.name = "Neu von nebenan".into();
            other.save_connection(&c).unwrap();
            drop(go);
            settle(&mut app);
            assert!(!app.folder(&f).unwrap().deleted && !app.conn(&c.id).unwrap().deleted);
            assert!(app.undo_step().is_none());
            let m = messages(&mut app);
            assert!(m.len() == 1 && m[0].contains(&app.describe(&Node::Folder(f.clone()))), "{m:?}");
        }

        /// Löschen und gleich Strg+Z: es zählt dieses Löschen. Scheitert es, bleibt ein älteres, wie es
        /// ist.
        #[test]
        fn undo_belongs_to_its_delete() {
            let (mut app, mut srv, _g, [a, b], _) = filled();
            delete_now(&mut app, &Node::Conn(a.clone()));
            settle(&mut app);
            let go = hold(&app, false);
            delete_now(&mut app, &Node::Conn(b.clone()));
            app.undo_last_delete();
            drop(go);
            settle(&mut app);
            let deleted = |app: &App| [&a, &b].map(|id| app.conn(id).unwrap().deleted);
            assert_eq!(deleted(&app), [true, false]);
            // Der Upload scheitert, ohne dass der Server weg ist
            app.db.remote().unwrap().before_upload(Box::new({
                let file = srv.srv_file();
                move || {
                    let _ = std::fs::remove_file(file);
                }
            }));
            delete_now(&mut app, &Node::Conn(b.clone()));
            app.undo_last_delete();
            settle(&mut app);
            let m = messages(&mut app);
            assert_eq!(m.len(), 1, "das Löschen ist gescheitert: {m:?}");
            assert_eq!(deleted(&app), [true, false], "das ältere bleibt gelöscht");
            srv.stop();
        }

        /// Duplizieren, dann sperrt der Leerlauf: der Dialog der Kopie kommt erst nach dem Entsperren.
        #[test]
        fn duplicate_opens_nothing_while_locked() {
            let (mut app, _srv, _g, [a, _], _) = filled();
            app.new_dialogs.clear();
            let go = hold(&app, true);
            duplicate(&mut app, &a);
            pump_until(&mut app, |a| a.conns.len() == 3);
            app.lock();
            drop(go);
            settle(&mut app);
            app.pump_saves();
            assert!(app.dialogs.is_empty() && app.new_dialogs.is_empty());
            let pw = crate::dbfile::file::Login { password: crate::testutil::PASSWORD.into(), keyfile: None, ..Default::default() };
            assert!(app.unlock(&pw));
            app.pump_saves();
            assert_eq!(app.new_dialogs.len(), 1);
        }
    }
}
