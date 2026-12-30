//! Ansicht > Toolbar > Toolbar anpassen (auch im Kontextmenü der Werkzeugleiste): Reihenfolge und Sichtbarkeit der
//! Einträge, Beschriftung und Größe, gezeichnet von `frameject::toolbar::Editor`. Erst OK schreibt, nach
//! `databases.json` und ins Konto.

use crate::app::{App, DialogView};
use crate::i18n::t;
use crate::icons::Glyph;
use crate::mainui::{set_toolbar_style, toolbar_item, toolbar_order, toolbar_style, TOOLBAR_KEYS, TOOLBAR_ORDER_KEY};
use crate::ui_util;
use egui::vec2;
use frameject::toolbar::{Editor, Entry, Items};

/// Dialog "Toolbar anpassen ..." öffnen, mit dem Stand der Werkzeugleiste.
pub fn open(app: &mut App) {
    let d = ToolbarDlg::new(app);
    app.open_dialog(Box::new(d));
}

pub(crate) struct ToolbarDlg(pub(crate) Editor);

/// Ab Werk sichtbar? (Standardwert des Schalters)
fn default_on(key: &str) -> bool {
    crate::defaults::APP_DEFAULTS.iter().find(|(k, _)| *k == key).is_some_and(|(_, v)| v.eq_ignore_ascii_case("true"))
}

fn factory() -> Items {
    TOOLBAR_KEYS.iter().map(|k| (*k, default_on(k))).collect()
}

impl ToolbarDlg {
    fn new(app: &App) -> Self {
        ToolbarDlg(Editor::new(toolbar_order(app).into_iter().map(|k| (k, app.cfg_bool(k))).collect(), factory(), toolbar_style(app)))
    }

    /// Reihenfolge, Haken und Aussehen schreiben (`set_cfg`, landet über `GLOBAL_KEYS` in `databases.json`),
    /// danach in einem Zug ins Konto (`flush_account`).
    fn apply(&self, app: &mut App) {
        let order: Vec<&str> = self.0.items.iter().map(|(k, _)| *k).collect();
        app.set_cfg(TOOLBAR_ORDER_KEY, &order.join(","));
        for (k, on) in &self.0.items {
            app.set_cfg_bool(k, *on);
        }
        set_toolbar_style(app, self.0.style);
        app.flush_account();
    }
}

impl DialogView for ToolbarDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut open = true;
        let mut close = false;
        let mut ok = false;
        let title = t("Toolbar anpassen", "Customize toolbar");
        ui_util::titled(
            ctx,
            egui::Window::new(title).id(egui::Id::unique("toolbar_dlg")).collapsible(false).resizable(false).order(egui::Order::Foreground).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).fixed_size(vec2(Editor::WIDTH, 0.0)),
            Glyph::Wrench,
            title,
            Some(&mut open),
            |ui| {
                self.0.show(ui, |key| {
                    let (icon, label) = toolbar_item(key);
                    let hint = if key == "ToolbarAudit" || key == "ToolbarUsers" { t("Erscheint nur bei Administratoren", "Only shown to administrators") } else { "" };
                    Some(Entry { icon: Box::new(icon), label, hint })
                });
                ui.add_space(8.0);
                ui_util::footer_right(ui, |ui| {
                    if ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), true).clicked() {
                        close = true;
                    }
                    if ui_util::icon_button(ui, Glyph::Check, "OK", true).clicked() {
                        ok = true;
                    }
                });
            },
        );
        if ok {
            self.apply(app);
            close = true;
        }
        open && !close
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use frameject::toolbar::{Size, Style};

    fn dlg() -> ToolbarDlg {
        ToolbarDlg(Editor::new(TOOLBAR_KEYS.iter().map(|k| (*k, true)).collect(), factory(), Default::default()))
    }

    fn keys(d: &ToolbarDlg) -> Vec<&'static str> {
        d.0.items.iter().map(|(k, _)| *k).collect()
    }

    /// Standard: Reihenfolge und Haken wie ab Werk, die Auswahl bleibt beim selben Eintrag.
    #[test]
    fn standard_resets_order_and_checks() {
        let mut d = dlg();
        d.0.items.reverse();
        d.0.items[0].1 = false;
        d.0.items[4].1 = false;
        d.0.sel = 0;
        assert_eq!(d.0.items[0].0, "ToolbarTabSwap");
        d.0.standard();
        assert_eq!(keys(&d), TOOLBAR_KEYS.to_vec());
        assert!(d.0.items.iter().all(|(k, on)| *on == default_on(k)));
        let off: Vec<&str> = d.0.items.iter().filter(|(_, on)| !on).map(|(k, _)| *k).collect();
        assert_eq!(off, ["ToolbarUsers", "ToolbarSettings", "ToolbarCredentials", "ToolbarQuickConnect", "ToolbarAudit", "ToolbarTabSwap"], "ab Werk aus");
        assert_eq!((d.0.style, crate::defaults::APP_DEFAULTS.contains(&("ToolbarSize", Size::default().setting()))), (Style::default(), true), "Größe wie ab Werk");
        assert_eq!(d.0.sel, TOOLBAR_KEYS.len() - 1, "Auswahl bleibt bei Automatischer Tabwechsel");
    }

    /// Der Dialog zeigt SSH-Schlüssel mit Haken hinter OTP, auch bei einer Reihenfolge, die vor
    /// dem Knopf gespeichert wurde.
    #[test]
    fn lists_ssh_keys_after_otp() {
        let (_g, mut app) = crate::testutil::demo_app("tbdlg-ssh", None);
        let old: Vec<&str> = TOOLBAR_KEYS.iter().rev().copied().filter(|k| *k != "ToolbarSshKeys").collect();
        app.set_cfg(TOOLBAR_ORDER_KEY, &old.join(","));
        let d = ToolbarDlg::new(&app);
        let at = |k: &str| d.0.items.iter().position(|(x, _)| *x == k).unwrap();
        assert_eq!(at("ToolbarSshKeys"), at("ToolbarOtp") + 1);
        assert!(d.0.items[at("ToolbarSshKeys")].1, "ab Werk an");
        assert_eq!(d.0.items.len(), TOOLBAR_KEYS.len());
    }

    /// OK schreibt Reihenfolge und Haken gleich ins Konto, danach steht nichts mehr aus.
    #[test]
    fn apply_flushes_to_account() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-t7-toolbar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let mut d = dlg();
        d.0.items.reverse();
        d.0.items[0].1 = false;
        d.0.style = Style { size: Size::Large, labels: false };
        d.apply(&mut app);
        assert_eq!(toolbar_style(&app), d.0.style);
        assert!(app.account_pending.is_empty() && app.account_due.is_none(), "nichts steht mehr aus");
        let v = app.db.file().unwrap().own_prefs().view.unwrap_or_default();
        assert_eq!(v.get("ToolbarTabSwap").map(String::as_str), Some("False"));
        assert_eq!((v.get("ToolbarSize").map(String::as_str), v.get("ToolbarLabels").map(String::as_str)), (Some("Large"), Some("False")));
        assert_eq!(v.get(TOOLBAR_ORDER_KEY).map(String::as_str), Some(keys(&d).join(",").as_str()));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
