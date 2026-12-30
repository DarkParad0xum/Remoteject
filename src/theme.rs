//! Themes und Schriften kommen aus Frameject, hier nur die Schrift des eingebauten Terminals dazu.

pub use frameject::theme::*;

/// Lädt die Schrift des Programms (`setting` wie in `UiFont`) und die des Terminals.
pub fn install_fonts(ctx: &egui::Context, setting: &str) {
    // Merkt sich, dass geladen ist: ein Wechsel im Menü behält dann, was hier dazukommt
    frameject::fonts::install(ctx, setting);
    let mut fonts = frameject::fonts::font_definitions();
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    install_terminal_fonts(&mut fonts, &std::path::Path::new(&windir).join("Fonts"));
    frameject::fonts::set_ui(&mut fonts, setting);
    ctx.set_fonts(fonts);
}

/// Schriftfamilie des eingebauten Terminals, fett mit `_bold` dahinter
pub const TERMINAL: &str = "terminal";

/// Cascadia Mono, sonst Consolas (beide bringt Windows mit), jeweils normal und fett. `None`, wenn
/// keine da ist oder sich nicht lesen lässt (egui bräche sonst ab).
fn terminal_font_data(dir: &std::path::Path) -> Option<(egui::FontData, egui::FontData)> {
    use skrifa::MetadataProvider;
    let read = |file: &str| {
        let bytes = std::fs::read(dir.join(file)).ok()?;
        let font = skrifa::FontRef::new(&bytes).ok()?;
        font.charmap().map('a')?;
        let variable = font.axes().iter().any(|a| a.tag() == skrifa::Tag::new(b"wght"));
        Some((bytes, variable))
    };
    if let Some((bytes, variable)) = read("CascadiaMono.ttf") {
        let regular = egui::FontData::from_owned(bytes.clone());
        let mut bold = egui::FontData::from_owned(bytes);
        if variable {
            bold.tweak.coords = egui::epaint::text::VariationCoords::new([(b"wght", 700.0)]);
        }
        return Some((regular, bold));
    }
    let (regular, _) = read("consola.ttf")?;
    let bold = read("consolab.ttf").map_or_else(|| regular.clone(), |(b, _)| b);
    Some((egui::FontData::from_owned(regular), egui::FontData::from_owned(bold)))
}

/// Legt die Familien [`TERMINAL`] und `terminal_bold` an, immer: ohne passende Schrift aus
/// `fonts_dir` mit egui-Monospace. Was der Schrift fehlt, kommt ebenfalls von dort.
fn install_terminal_fonts(fonts: &mut egui::FontDefinitions, fonts_dir: &std::path::Path) {
    let mono = fonts.families.get(&egui::FontFamily::Monospace).cloned().unwrap_or_default();
    let found = terminal_font_data(fonts_dir);
    for (i, name) in [TERMINAL.to_string(), format!("{TERMINAL}_bold")].into_iter().enumerate() {
        let mut chain = mono.clone();
        if let Some((regular, bold)) = &found {
            let data = if i == 0 { regular.clone() } else { bold.clone() };
            fonts.font_data.insert(name.clone(), std::sync::Arc::new(data));
            chain.insert(0, name.clone());
        }
        fonts.families.insert(egui::FontFamily::Name(name.into()), chain);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::FontFamily;

    /// Wechselt jemand im Menü die Schrift des Programms, bleibt die des Terminals.
    #[test]
    fn terminal_font_survives_font_change() {
        let ctx = egui::Context::default();
        let run = |ctx: &egui::Context| ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
        install_fonts(&ctx, "");
        run(&ctx);
        for name in frameject::fonts::UI_FONTS {
            frameject::fonts::install(&ctx, name);
            run(&ctx);
            assert!(ctx.fonts(|f| f.definitions().families.contains_key(&FontFamily::Name(TERMINAL.into()))), "{name}");
        }
    }

    #[test]
    fn terminal_families_always_exist() {
        let family = |f: &egui::FontDefinitions, n: &str| f.families.get(&FontFamily::Name(n.into())).cloned();
        let mut none = egui::FontDefinitions::default();
        install_terminal_fonts(&mut none, std::path::Path::new("Z:\\gibt-es-nicht"));
        let mono = none.families[&FontFamily::Monospace].clone();
        assert_eq!(family(&none, "terminal"), Some(mono.clone()));
        assert_eq!(family(&none, "terminal_bold"), Some(mono));

        let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        let mut real = egui::FontDefinitions::default();
        install_terminal_fonts(&mut real, &std::path::Path::new(&windir).join("Fonts"));
        assert_eq!(family(&real, "terminal").unwrap()[0], "terminal");
        assert_eq!(family(&real, "terminal_bold").unwrap()[0], "terminal_bold");
    }
}
