//! Was sich die Verwaltung selbst merkt (Aussehen, Fenster), nicht die Einstellungen des Servers. Neben der exe, beim Dienst im
//! Profil: dort darf ein Programmordner nicht beschrieben werden.

use std::path::PathBuf;

use frameject::i18n::Lang;
use frameject::placement::Place;
use frameject::theme::{Choice, ThemeMode};

use crate::control::Target;

const FILE: &str = "Remoteject-Server-Manager.ini";

#[derive(Clone, PartialEq, Debug)]
pub struct Prefs {
    pub look: Choice,
    pub font: String,
    /// Schriftgröße in Prozent
    pub size: u32,
    /// `None`: wie Windows
    pub lang: Option<Lang>,
    pub size_locked: bool,
    pub tree_width: Option<f32>,
    pub place: Option<Place>,
    pub maximized: bool,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs { look: Choice::default(), font: frameject::fonts::UI_FONTS[0].into(), size: frameject::view::STANDARD_SIZE, lang: None, size_locked: false, tree_width: None, place: None, maximized: false }
    }
}

/// Ordner für diese Datei, für Absturzberichte und für das, was `--quit` sich merkt.
pub fn dir(target: &Target) -> PathBuf {
    if target.service {
        PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_else(|| ".".into())).join("Remoteject-Server")
    } else {
        target.dir.clone()
    }
}

/// Sprache von Oberfläche und Meldungen, ohne Wahl die von Windows.
pub fn set_lang(lang: Option<Lang>) {
    let lang = lang.unwrap_or_else(|| {
        // Die Hauptsprache steht in den unteren zehn Bit, 7 ist Deutsch.
        // SAFETY: der Aufruf hat keine Vorbedingungen.
        let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        if id & 0x3FF == 7 { Lang::De } else { Lang::En }
    });
    frameject::i18n::set_lang(lang);
    remoteject_server::i18n::set_english(lang == Lang::En);
}

impl Prefs {
    pub fn load(target: &Target) -> Prefs {
        let mut p = Prefs::default();
        for line in std::fs::read_to_string(dir(target).join(FILE)).unwrap_or_default().lines() {
            if let Some((name, value)) = line.split_once('=') {
                p.set(name.trim(), value.trim());
            }
        }
        p
    }

    /// Eine Einstellung nach Namen, Unbekanntes aus einer neueren Version bleibt außen vor.
    pub fn set(&mut self, name: &str, value: &str) {
        match name {
            "Design" => self.look.mode = ThemeMode::from_setting(value),
            "Theme" => self.look.set_look(value),
            "Gloss" => self.look.gloss = value == "1",
            "Font" => self.font = value.into(),
            "TextSize" => self.size = frameject::view::known_size(value.parse().unwrap_or_default()),
            "Language" => self.lang = (!value.is_empty()).then(|| frameject::i18n::lang_from_setting(value)),
            "SizeLocked" => self.size_locked = value == "1",
            "TreeWidth" => self.tree_width = value.parse().ok(),
            "Place" => self.place = Place::parse(value),
            "Maximized" => self.maximized = value == "1",
            _ => {}
        }
    }

    pub fn save(&self, target: &Target) -> std::io::Result<()> {
        let yes = |b: bool| (b as u8).to_string();
        let mut lines = vec![
            ("Design", self.look.mode.setting().to_string()),
            ("Theme", self.look.look_setting()),
            ("Gloss", yes(self.look.gloss)),
            ("Font", self.font.clone()),
            ("TextSize", self.size.to_string()),
            ("Language", self.lang.map(frameject::i18n::lang_setting).unwrap_or_default().to_string()),
            ("SizeLocked", yes(self.size_locked)),
            ("Maximized", yes(self.maximized)),
        ];
        lines.extend(self.tree_width.map(|w| ("TreeWidth", w.to_string())));
        lines.extend(self.place.map(|p| ("Place", p.to_string())));
        let dir = dir(target);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(FILE), lines.iter().map(|(n, v)| format!("{n}={v}\r\n")).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let d = crate::control::tests::folder("prefs");
        let target = Target::folder(&d);
        assert_eq!(Prefs::load(&target), Prefs::default(), "ohne Datei");
        let p = Prefs {
            look: Choice::new(ThemeMode::Dark, "kiesel glut", false),
            font: "Segoe UI".into(),
            size: 125,
            lang: Some(Lang::En),
            size_locked: true,
            tree_width: Some(180.0),
            place: Place::parse("10:20:800:600:96"),
            maximized: true,
        };
        p.save(&target).unwrap();
        assert_eq!(Prefs::load(&target), p);
        let _ = std::fs::remove_dir_all(&d);
    }
}
