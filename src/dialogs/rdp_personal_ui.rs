//! Block-Editor der persönlichen RDP-Anzeige: Einstellungen (Standard) und Verbindung bearbeiten
//! (Ausnahme). Die Bedienelemente sind dieselben wie im Verbindungsdialog (`proto_ui`), sie
//! arbeiten hier auf einer Hilfs-`RdpSettings`, aus der nur die Felder des Blocks zurückgelesen werden.

use crate::app::App;
use crate::dialogs::proto_ui;
use crate::i18n::t;
use crate::model::RdpSettings;
use crate::rdp_personal::{LookVals, SoundVals, WindowVals};
use crate::ui_util::group_box;
use egui::Ui;

/// Woher ein Block seine Werte nimmt. Der Standard kennt nur `Connection` und `Own`,
/// die Ausnahme alle drei (`Inherit` = wie mein Standard).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockState {
    Inherit,
    Connection,
    Own,
}

/// Breite der Auswahllisten in einer Spalte
fn col_w(ui: &Ui) -> f32 {
    (ui.available_width() - 12.0).max(60.0)
}

/// Umschalter eines Blocks. Die Werte lässt er stehen; die Ausnahme zeigt danach die der neuen
/// Quelle (`rdp_exception::follow`), "eigene Werte" beginnt mit dem zuletzt Gezeigten.
fn switch(ui: &mut Ui, id: &str, state: &mut BlockState, for_exception: bool, enabled: bool) {
    ui.add_enabled_ui(enabled, |ui| {
        ui.push_id((id, "rdp_block_state"), |ui| {
            if for_exception {
                ui.selectable_value(state, BlockState::Inherit, t("wie mein Standard", "as my default"));
                ui.selectable_value(state, BlockState::Connection, t("wie Verbindung", "as connection"));
                ui.selectable_value(state, BlockState::Own, t("eigene Werte", "own values"));
            } else {
                ui.selectable_value(state, BlockState::Connection, t("wie Verbindung", "as connection"));
                ui.selectable_value(state, BlockState::Own, t("persönlich", "personal"));
            }
        });
    });
}

/// Ein Block: Titel, Umschalter, darunter die Werte (nur bei `Own` bedienbar).
fn block<V>(
    ui: &mut Ui,
    title: &str,
    id: &str,
    for_exception: bool,
    enabled: bool,
    st: &mut (BlockState, V),
    from: impl Fn(&RdpSettings) -> V,
    apply: impl Fn(&V, &mut RdpSettings),
    show: impl FnOnce(&mut Ui, &mut RdpSettings),
) {
    group_box(ui, title, |ui| {
        // Ein Standard kennt `Inherit` nicht
        if !for_exception && st.0 == BlockState::Inherit {
            st.0 = BlockState::Connection;
        }
        ui.horizontal_wrapped(|ui| switch(ui, id, &mut st.0, for_exception, enabled));
        ui.add_space(4.0);
        let own = st.0 == BlockState::Own;
        let mut scratch = RdpSettings::default();
        apply(&st.1, &mut scratch);
        ui.add_enabled_ui(enabled && own, |ui| show(ui, &mut scratch));
        if enabled && own {
            st.1 = from(&scratch);
        }
    });
}

/// Die drei Blöcke nebeneinander, untereinander, wenn der Platz dafür nicht reicht. `id` trennt die Bedienelemente mehrerer Editoren
/// (etwa die Verbindungs-ID bei der Ausnahme).
#[allow(clippy::too_many_arguments)]
pub fn block_editor(
    ui: &mut Ui,
    app: &App,
    id: &str,
    for_exception: bool,
    window: &mut (BlockState, WindowVals),
    look: &mut (BlockState, LookVals),
    sound: &mut (BlockState, SoundVals),
    enabled: bool,
) {
    let mut first = |ui: &mut Ui| {
        block(
            ui,
            t("Fenster und Auflösung", "Window and resolution"),
            id,
            for_exception,
            enabled,
            window,
            WindowVals::from_settings,
            |v, s| v.apply(s),
            |ui, s| {
                let w = col_w(ui);
                proto_ui::rdp_art(ui, app, s, id, w);
                proto_ui::rdp_resolution(ui, app, s, id, w);
                proto_ui::rdp_high_dpi_own(ui, s, id, w);
                ui.add_space(4.0);
                proto_ui::rdp_smart_sizing(ui, s);
                proto_ui::rdp_dynamic(ui, s);
            },
        );
    };
    let mut second = |ui: &mut Ui| {
        block(
            ui,
            t("Darstellung", "Appearance"),
            id,
            for_exception,
            enabled,
            look,
            LookVals::from_settings,
            |v, s| v.apply(s),
            |ui, s| {
                let w = col_w(ui);
                proto_ui::rdp_colors(ui, s, id, w);
                ui.add_space(4.0);
                ui.checkbox(&mut s.show_drag_contents, t("Fensterinhalt beim Ziehen anzeigen", "Show window contents while dragging"));
                ui.checkbox(&mut s.background, t("Hintergrundbild", "Desktop background"));
                ui.checkbox(&mut s.themes, t("Designs", "Visual styles"));
                ui.checkbox(&mut s.menu_animations, t("Menü  Fensteranimationen", "Menu and window animation"));
                ui.checkbox(&mut s.font_smoothing, t("Schriftartglättung", "Font smoothing"));
            },
        );
    };
    let mut third = |ui: &mut Ui| {
        block(
            ui,
            t("Sound und Tastatur", "Sound and keyboard"),
            id,
            for_exception,
            enabled,
            sound,
            SoundVals::from_settings,
            |v, s| v.apply(s),
            |ui, s| {
                let w = col_w(ui);
                proto_ui::rdp_sound(ui, s, id, w);
                proto_ui::rdp_keys(ui, s, id, w);
            },
        );
    };
    if ui.available_width() < 600.0 {
        first(ui);
        second(ui);
        third(ui);
    } else {
        ui.columns(3, |cols| {
            // Ohne `vertical` zöge egui umbrochene Beschriftungen auf die volle Spaltenbreite auseinander
            cols[0].vertical(&mut first);
            cols[1].vertical(&mut second);
            cols[2].vertical(&mut third);
        });
    }
}
