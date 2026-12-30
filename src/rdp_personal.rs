//! Persönliche RDP-Anzeige je Konto: Standard und Ausnahmen je Verbindung, gelegt über die
//! Einstellungen der Verbindung (reine Funktion, ohne Zugriff auf Datei oder Oberfläche).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{RdpDisplay, RdpSettings, Where3};

/// Block "Fenster und Auflösung". Fehlt einem Block ein Feld (eine neuere Fassung hat es
/// entfernt), gilt dessen Standardwert (`serde(default)`, auch bei den anderen Blöcken).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowVals {
    pub display: RdpDisplay,
    pub resolution: String,
    pub smart_sizing: bool,
    pub dynamic_resolution: bool,
    /// `None` = wie die Verbindung, auch wenn der Block sonst eigene Werte hat (ältere Blöcke
    /// kennen das Feld nicht und sollen die Verbindung nicht überstimmen)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub high_dpi: Option<bool>,
}

impl WindowVals {
    pub fn from_settings(s: &RdpSettings) -> Self {
        WindowVals {
            display: s.display,
            resolution: s.resolution.clone(),
            smart_sizing: s.smart_sizing,
            dynamic_resolution: s.dynamic_resolution,
            high_dpi: s.high_dpi,
        }
    }

    pub fn apply(&self, s: &mut RdpSettings) {
        s.display = self.display;
        s.resolution = self.resolution.clone();
        s.smart_sizing = self.smart_sizing;
        s.dynamic_resolution = self.dynamic_resolution;
        if self.high_dpi.is_some() {
            s.high_dpi = self.high_dpi;
        }
    }
}

/// Block "Darstellung"
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LookVals {
    pub color_depth: u8,
    pub background: bool,
    pub themes: bool,
    pub font_smoothing: bool,
    pub menu_animations: bool,
    pub show_drag_contents: bool,
}

impl LookVals {
    pub fn from_settings(s: &RdpSettings) -> Self {
        LookVals {
            color_depth: s.color_depth,
            background: s.background,
            themes: s.themes,
            font_smoothing: s.font_smoothing,
            menu_animations: s.menu_animations,
            show_drag_contents: s.show_drag_contents,
        }
    }

    pub fn apply(&self, s: &mut RdpSettings) {
        s.color_depth = self.color_depth;
        s.background = self.background;
        s.themes = self.themes;
        s.font_smoothing = self.font_smoothing;
        s.menu_animations = self.menu_animations;
        s.show_drag_contents = self.show_drag_contents;
    }
}

/// Block "Sound und Tastatur"
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundVals {
    pub sound: Where3,
    pub audio_capture: bool,
    pub keyboard_hook: Where3,
}

impl SoundVals {
    pub fn from_settings(s: &RdpSettings) -> Self {
        SoundVals { sound: s.sound, audio_capture: s.audio_capture, keyboard_hook: s.keyboard_hook }
    }

    pub fn apply(&self, s: &mut RdpSettings) {
        s.sound = self.sound;
        s.audio_capture = self.audio_capture;
        s.keyboard_hook = self.keyboard_hook;
    }
}

/// Persönlicher Standard: je Block fehlt er (wie die Verbindung) oder hat eigene Werte.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RdpDefault {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowVals>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<LookVals>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<SoundVals>,
}

impl RdpDefault {
    pub fn is_empty(&self) -> bool {
        self.window.is_none() && self.look.is_none() && self.sound.is_none()
    }
}

/// Block einer Ausnahme: `Connection` = wie die Verbindung, `Own` = eigene Werte
/// (fehlt der Block ganz, gilt der persönliche Standard).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ExBlock<T> {
    Connection,
    Own(T),
}

/// Ausnahme für eine Verbindung
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RdpException {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<ExBlock<WindowVals>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<ExBlock<LookVals>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<ExBlock<SoundVals>>,
}

impl RdpException {
    pub fn is_empty(&self) -> bool {
        self.window.is_none() && self.look.is_none() && self.sound.is_none()
    }
}

/// Wert eines Blocks: Ausnahme, dann Standard, sonst bleibt die Verbindung.
fn pick<'a, T>(ex: Option<&'a ExBlock<T>>, def: Option<&'a T>) -> Option<&'a T> {
    match ex {
        Some(ExBlock::Connection) => None,
        Some(ExBlock::Own(v)) => Some(v),
        None => def,
    }
}

/// Legt Ausnahme, persönlichen Standard und Verbindung je Block in dieser Reihenfolge übereinander.
/// Andere Felder bleiben unberührt, bei `remoteapp` auch der Block Fenster und Auflösung.
pub fn apply_personal(s: &mut RdpSettings, def: &RdpDefault, ex: Option<&RdpException>) {
    if !s.remoteapp {
        if let Some(v) = pick(ex.and_then(|e| e.window.as_ref()), def.window.as_ref()) {
            v.apply(s);
        }
    }
    if let Some(v) = pick(ex.and_then(|e| e.look.as_ref()), def.look.as_ref()) {
        v.apply(s);
    }
    if let Some(v) = pick(ex.and_then(|e| e.sound.as_ref()), def.sound.as_ref()) {
        v.apply(s);
    }
}

/// Ausnahme zu `conn_id`, ohne Groß/Klein.
pub fn exception_for<'a>(map: &'a BTreeMap<String, RdpException>, conn_id: &str) -> Option<&'a RdpException> {
    map.get(conn_id).or_else(|| map.iter().find(|(k, _)| k.eq_ignore_ascii_case(conn_id)).map(|(_, v)| v))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> RdpSettings {
        RdpSettings { display: RdpDisplay::Fullscreen, resolution: "1024x768".into(), color_depth: 16, ..RdpSettings::default() }
    }

    fn win(d: RdpDisplay, r: &str) -> WindowVals {
        WindowVals { display: d, resolution: r.into(), smart_sizing: false, dynamic_resolution: false, high_dpi: None }
    }

    fn look() -> LookVals {
        LookVals { color_depth: 24, background: false, themes: false, font_smoothing: false, menu_animations: false, show_drag_contents: false }
    }

    fn sound() -> SoundVals {
        SoundVals { sound: Where3::Third, audio_capture: true, keyboard_hook: Where3::Remote }
    }

    #[test]
    fn default_overrides_connection_per_block() {
        let mut s = conn();
        let def = RdpDefault { window: Some(win(RdpDisplay::Tab, "1920x1200")), ..RdpDefault::default() };
        apply_personal(&mut s, &def, None);
        assert_eq!(s.display, RdpDisplay::Tab);
        assert_eq!(s.resolution, "1920x1200");
        assert_eq!(s.color_depth, 16);
    }

    /// Hohe DPI: ein Block ohne Angabe lässt den Wert der Verbindung stehen, mit Angabe gilt seiner.
    #[test]
    fn high_dpi_only_overrides_when_set() {
        for (conn_val, own, want) in [(Some(true), None, Some(true)), (Some(true), Some(false), Some(false)), (None, Some(true), Some(true)), (None, None, None)] {
            let mut s = RdpSettings { high_dpi: conn_val, ..conn() };
            let def = RdpDefault { window: Some(WindowVals { high_dpi: own, ..win(RdpDisplay::Tab, "1920x1200") }), ..RdpDefault::default() };
            apply_personal(&mut s, &def, None);
            assert_eq!(s.high_dpi, want, "{conn_val:?} {own:?}");
        }
        // Gespeichertes von früher bleibt lesbar und unverändert
        let json = serde_json::to_string(&win(RdpDisplay::Tab, "1x1")).unwrap();
        assert!(!json.contains("high_dpi"), "{json}");
        assert_eq!(serde_json::from_str::<WindowVals>(&json).unwrap().high_dpi, None);
    }

    #[test]
    fn exception_beats_default() {
        let mut s = conn();
        let def = RdpDefault { window: Some(win(RdpDisplay::Tab, "1920x1200")), ..RdpDefault::default() };
        let ex = RdpException { window: Some(ExBlock::Own(win(RdpDisplay::Window, "1280x1024"))), ..RdpException::default() };
        apply_personal(&mut s, &def, Some(&ex));
        assert_eq!(s.resolution, "1280x1024");
        assert_eq!(s.display, RdpDisplay::Window);
    }

    #[test]
    fn exception_connection_beats_default() {
        let mut s = conn();
        let def = RdpDefault { window: Some(win(RdpDisplay::Tab, "1920x1200")), ..RdpDefault::default() };
        let ex = RdpException { window: Some(ExBlock::Connection), ..RdpException::default() };
        apply_personal(&mut s, &def, Some(&ex));
        assert_eq!(s.display, RdpDisplay::Fullscreen);
        assert_eq!(s.resolution, "1024x768");
    }

    #[test]
    fn missing_exception_block_falls_to_default() {
        let mut s = conn();
        let def = RdpDefault { window: Some(win(RdpDisplay::Tab, "1920x1200")), ..RdpDefault::default() };
        let ex = RdpException { look: Some(ExBlock::Own(look())), ..RdpException::default() };
        apply_personal(&mut s, &def, Some(&ex));
        assert_eq!(s.display, RdpDisplay::Tab);
        assert_eq!(s.resolution, "1920x1200");
        assert_eq!(s.color_depth, 24);
    }

    #[test]
    fn remoteapp_ignores_window_block() {
        let mut s = RdpSettings { remoteapp: true, ..conn() };
        let def = RdpDefault { window: Some(win(RdpDisplay::Tab, "1920x1200")), look: Some(look()), ..RdpDefault::default() };
        let ex = RdpException { window: Some(ExBlock::Own(win(RdpDisplay::Window, "1280x1024"))), ..RdpException::default() };
        apply_personal(&mut s, &def, Some(&ex));
        assert_eq!(s.display, RdpDisplay::Fullscreen);
        assert_eq!(s.resolution, "1024x768");
        assert_eq!(s.color_depth, 24);
    }

    #[test]
    fn other_fields_untouched() {
        let mut s = RdpSettings {
            clipboard: false,
            drives: vec!["C:".into()],
            gateway_server: "gw".into(),
            bitmap_caching: false,
            disable_compression: true,
            ..conn()
        };
        let before = s.clone();
        let def = RdpDefault { window: Some(win(RdpDisplay::Tab, "1x1")), look: Some(look()), sound: Some(sound()) };
        let ex = RdpException { window: Some(ExBlock::Own(win(RdpDisplay::Window, "2x2"))), look: Some(ExBlock::Own(look())), sound: Some(ExBlock::Own(sound())) };
        apply_personal(&mut s, &def, Some(&ex));
        assert_eq!(s.clipboard, before.clipboard);
        assert_eq!(s.drives, before.drives);
        assert_eq!(s.gateway_server, before.gateway_server);
        assert_eq!(s.bitmap_caching, before.bitmap_caching);
        assert_eq!(s.disable_compression, before.disable_compression);
    }

    /// Der Fensterblock kennt keinen Haken "Mehrere Monitore" mehr: ein alter liest sich ohne
    /// Fehler und fällt weg, die Art bleibt.
    #[test]
    fn window_block_without_multimon() {
        let v = serde_json::to_value(WindowVals { display: RdpDisplay::FullscreenMulti, ..WindowVals::default() }).unwrap();
        assert!(v.get("multimon").is_none(), "{v}");
        assert_eq!(v["display"], "FullscreenMulti");
        let old: WindowVals = serde_json::from_str(r#"{"display":"Fullscreen","resolution":"800x600","multimon":true}"#).expect("liest sich");
        assert_eq!((old.display, old.resolution.as_str()), (RdpDisplay::Fullscreen, "800x600"));
        assert!(serde_json::to_value(&old).unwrap().get("multimon").is_none());
    }

    #[test]
    fn exception_lookup_ignores_case() {
        let mut m = BTreeMap::new();
        m.insert("ABC".to_string(), RdpException::default());
        assert!(exception_for(&m, "abc").is_some());
        assert!(exception_for(&m, "abd").is_none());
    }
}
