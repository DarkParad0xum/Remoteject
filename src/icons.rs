//! Eigene, gezeichnete Symbole. Die Ids der Systemicons stehen in den Datenbanken und bleiben, wie sie sind.

use egui::{pos2, vec2, Color32, Painter, Pos2, Rect, Stroke};

pub const ICON_ROOT: &str = "E933AD6A-3F9E-45EA-B8E4-21586AB4E3AF";
pub const ICON_FOLDER: &str = "E6672713-A42A-4395-B483-218D2AD53E74";
pub const ICON_RDP: &str = "CB253433-7C84-48E4-8675-599024761E68";
pub const ICON_PUTTY: &str = "A4A11C6E-1027-4B63-8F77-2428F161C957";
pub const ICON_VNC: &str = "D8A00BF7-D94C-433B-B193-3C368B3C3748";
pub const ICON_WEB: &str = "CA771C71-DD08-476A-AAE8-F8E7065DB1C0";
pub const ICON_EXTAPP: &str = "ACC5553A-3334-40FF-AD95-1AE7D4F931A5";
/// Bis 1.6.5 das Symbol für jeden Dateitransfer
pub const ICON_SFTP: &str = "6C1F0B52-7C0E-4B52-9B0E-2D7A5E1F9C34";
pub const ICON_FTP: &str = "D64C5854-7C2E-457D-9634-4EDD433D5A7F";
pub const ICON_WEBDAV: &str = "326847EE-5F51-4A87-BD9E-75813B034F68";
/// Ordner gefunden (Suche)
pub const ICON_SERVER: &str = "23D8A95E-94B8-4FAD-CCC6-258EC5AAFE6D";
/// Verbunden (Active)
pub const ICON_EXTRA1: &str = "B3DCCFB9-A0EC-450E-86BB-343545975F59";
/// Reconnect an
pub const ICON_EXTRA2: &str = "43AD4771-0F62-4563-8612-F750BD69F504";
/// Ordner gelöscht
pub const ICON_EXTRA3: &str = "AAE67ABA-1C6D-4DCA-8C25-88BB164D26F2";
/// Verbindung gelöscht
pub const ICON_EXTRA4: &str = "4E6F6EBC-9738-49AC-B47E-4549EB6385B7";

pub const SYSTEM_ICONS: [(&str, Glyph); 15] = [
    (ICON_EXTRA1, Glyph::Connect),
    (ICON_EXTRA2, Glyph::Refresh),
    (ICON_EXTRA3, Glyph::Folder),
    (ICON_EXTRA4, Glyph::Monitor),
    (ICON_ROOT, Glyph::TowerNet),
    (ICON_FOLDER, Glyph::Folder),
    (ICON_RDP, Glyph::Tower),
    (ICON_PUTTY, Glyph::Terminal),
    (ICON_VNC, Glyph::Eye),
    (ICON_WEB, Glyph::Globe),
    (ICON_EXTAPP, Glyph::AppWindow),
    (ICON_SFTP, Glyph::Sftp),
    (ICON_FTP, Glyph::Transfer),
    (ICON_WEBDAV, Glyph::WebDav),
    (ICON_SERVER, Glyph::Search),
];

pub fn icon_for_protocol(p: crate::model::Protocol) -> &'static str {
    use crate::model::Protocol::*;
    match p {
        Rdp => ICON_RDP,
        Putty => ICON_PUTTY,
        Vnc => ICON_VNC,
        Web => ICON_WEB,
        ExtApp => ICON_EXTAPP,
        Sftp => ICON_SFTP,
        Ftp => ICON_FTP,
        WebDav => ICON_WEBDAV,
    }
}

pub fn system_glyph(id: &str) -> Option<Glyph> {
    SYSTEM_ICONS.iter().find(|(i, _)| i.eq_ignore_ascii_case(id)).map(|(_, g)| *g).or_else(|| folder_color_of(id).map(|[r, g, b]| Glyph::FolderRgb(r, g, b)))
}

/// Gemeinsamer Anfang der Ids farbiger Ordner; die letzten sechs Stellen sind die Farbe (RRGGBB).
const FOLDER_COLOR_PREFIX: &str = "F01DE5C0-C010-4000-8000-000000";

/// Farbige Ordner: die Grundfarben des Farbdialogs (`ui_util::BASIC_COLORS`, eine doppelt, also
/// 47), je ein Systemicon mit fester Id. Der gelbe Standardordner bleibt `ICON_FOLDER`.
pub fn folder_colors() -> Vec<(String, [u8; 3])> {
    let mut v: Vec<(String, [u8; 3])> = Vec::new();
    for c in crate::ui_util::BASIC_COLORS {
        if !v.iter().any(|(_, k)| *k == c) {
            v.push((folder_color_id(c), c));
        }
    }
    v
}

pub fn folder_color_id([r, g, b]: [u8; 3]) -> String {
    format!("{FOLDER_COLOR_PREFIX}{r:02X}{g:02X}{b:02X}")
}

/// Farbe eines farbigen Ordners nach Id, nur für Farben der Palette.
fn folder_color_of(id: &str) -> Option<[u8; 3]> {
    if id.len() != FOLDER_COLOR_PREFIX.len() + 6 || !id.is_char_boundary(FOLDER_COLOR_PREFIX.len()) || !id[..FOLDER_COLOR_PREFIX.len()].eq_ignore_ascii_case(FOLDER_COLOR_PREFIX) {
        return None;
    }
    let v = u32::from_str_radix(&id[FOLDER_COLOR_PREFIX.len()..], 16).ok()?;
    let c = [(v >> 16) as u8, (v >> 8) as u8, v as u8];
    crate::ui_util::BASIC_COLORS.contains(&c).then_some(c)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Glyph {
    /// Server-Turm (Standard-Symbol einer RDP-Verbindung im Baum)
    Tower,
    /// Server-Turm mit Netzwerk-Kugel (Wurzelordner "Verbindungen")
    TowerNet,
    Network,
    Folder,
    /// Ordner in einer Grundfarbe (`folder_colors`)
    FolderRgb(u8, u8, u8),
    Monitor,
    /// Computer der Remotehilfe, an dem jemand angemeldet ist
    MonitorReady,
    Terminal,
    Eye,
    Globe,
    /// Sprache: Karte mit "A", davor eine mit dem Zeichen 文
    Language,
    AppWindow,
    Server,
    Search,
    Overview,
    Lock,
    Connect,
    Disconnect,
    Logbook,
    Chart,
    Camera,
    TabSwap,
    Pin,
    Close,
    ChevronDown,
    Check,
    Cancel,
    Save,
    New,
    Edit,
    Delete,
    /// Papierkorb der Datenbank
    Trash,
    Copy,
    Refresh,
    User,
    Users,
    Info,
    Error,
    Warning,
    Help,
    Plugin,
    Key,
    /// Konsole mit Schlüssel davor: SSH-Schlüssel (`tabs::ssh_keys`)
    SshKey,
    Database,
    Wrench,
    Exit,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Palette,
    Image,
    Wol,
    Drive,
    Shield,
    Keyboard,
    Certificate,
    Open,
    Clear,
    Add,
    Remove,
    Bold,
    Italic,
    Underline,
    Mail,
    News,
    /// Fünfzackiger Stern (Favoriten)
    Star,
    /// Headset: Fernwartung über RustDesk
    RustDesk,
    /// Bildschirm mit Sprechblase: Remotehilfe
    RemoteHelp,
    /// Blatt mit Uhr: Änderungsprotokoll
    History,
    /// Ordner mit zwei Pfeilen: Dateitransfer
    Transfer,
    Sftp,
    WebDav,
    Pause,
    /// Übergeordnetes Verzeichnis
    FolderUp,
    /// Pfeil zurück: Rückgängig
    Undo,
}

fn c(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Fläche, Lasche und Rand eines farbigen Ordners. Lasche und Rand sind dunkler als die Fläche;
/// bei sehr dunklen Farben heller, und der Rand hebt sich dann vom Hintergrund des Designs ab,
/// damit Schwarz und Dunkelblau auf dunklem Grund nicht verschwinden (Weiß auf hellem Grund trägt
/// der dunklere Rand).
pub(crate) fn folder_shades(body: Color32, dark: bool) -> (Color32, Color32, Color32) {
    let mix = |a: Color32, b: Color32, t: f32| {
        let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
        c(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
    };
    let luma = (0.299 * body.r() as f32 + 0.587 * body.g() as f32 + 0.114 * body.b() as f32) / 255.0;
    if luma < 0.3 {
        let edge = if dark { Color32::from_gray(0xc8) } else { Color32::from_gray(0x80) };
        (body, mix(body, Color32::WHITE, 0.3), mix(body, edge, 0.6))
    } else {
        (body, mix(body, Color32::BLACK, 0.15), mix(body, Color32::BLACK, 0.4))
    }
}

/// Damit gehen die Symbole auch an die Bausteine aus Frameject.
impl frameject::icon::Icon for Glyph {
    fn paint(&self, p: &Painter, r: Rect, dark: bool, enabled: bool) {
        let mut p = p.clone();
        if !enabled {
            p.multiply_opacity(0.4);
        }
        paint(&p, r, *self, dark);
    }
}

/// Zeichnet ein Symbol in `rect` (quadratisch gedacht, typischerweise 16 px).
pub fn paint(p: &Painter, rect: Rect, g: Glyph, dark: bool) {
    let s = rect.width().min(rect.height());
    let r = Rect::from_center_size(rect.center(), vec2(s, s));
    let u = s / 16.0;
    let at = |x: f32, y: f32| pos2(r.left() + x * u, r.top() + y * u);
    let line = if dark { c(0xc8, 0xcc, 0xd2) } else { c(0x44, 0x4a, 0x55) };
    let st = |w: f32| Stroke::new(w * u, line);
    crate::icon_art::paint(p, r, g, dark);
    // Was in der Textfarbe steht oder Schrift ist, kommt hier; alles andere hat `icon_art` gezeichnet
    match g {
        Glyph::Pin => {
            p.rect_filled(Rect::from_min_max(at(5.0, 2.0), at(11.0, 9.0)), 0.5, line);
            p.line_segment([at(3.5, 9.0), at(12.5, 9.0)], Stroke::new(1.2 * u.max(0.8), line));
            p.line_segment([at(8.0, 9.0), at(8.0, 14.5)], Stroke::new(1.2 * u.max(0.8), line));
        }
        Glyph::Close => {
            p.line_segment([at(4.0, 4.0), at(12.0, 12.0)], st(1.5));
            p.line_segment([at(12.0, 4.0), at(4.0, 12.0)], st(1.5));
        }
        Glyph::ChevronDown => {
            p.add(egui::Shape::convex_polygon(vec![at(4.0, 6.0), at(12.0, 6.0), at(8.0, 10.5)], line, Stroke::NONE));
        }
        Glyph::Bold | Glyph::Italic | Glyph::Underline => {
            let t = match g {
                Glyph::Bold => "B",
                Glyph::Italic => "I",
                _ => "U",
            };
            p.text(r.center(), egui::Align2::CENTER_CENTER, t, egui::FontId::monospace(11.0 * u), Color32::WHITE);
        }
        _ => {}
    }
}

/// Zeichnet ein Verbindungs-/Ordnersymbol nach Id: Systemicon gezeichnet, Benutzericon als Textur.
pub fn paint_icon_id(ui: &egui::Ui, rect: Rect, id: &str, textures: &std::collections::HashMap<String, egui::TextureHandle>, dark: bool) {
    if let Some(g) = system_glyph(id) {
        paint(ui.painter(), rect, g, dark);
    } else if let Some(t) = textures.iter().find(|(k, _)| k.eq_ignore_ascii_case(id)).map(|(_, v)| v) {
        ui.painter().image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    } else {
        paint(ui.painter(), rect, Glyph::Monitor, dark);
    }
}

pub fn glyph_size() -> egui::Vec2 {
    vec2(16.0, 16.0)
}

pub fn _unused(_p: Pos2) {}

/// Alle Symbole mit Name.
#[cfg(test)]
pub(crate) const ALL: &[(Glyph, &str)] = &[
    (Glyph::Folder, "Ordner"), (Glyph::Tower, "RDP"), (Glyph::TowerNet, "Wurzel"), (Glyph::Terminal, "SSH"), (Glyph::Eye, "VNC"), (Glyph::Globe, "Web"),
    (Glyph::AppWindow, "Programm"), (Glyph::Search, "Suche"), (Glyph::Network, "Netzordner"), (Glyph::Monitor, "Einstellungen"), (Glyph::MonitorReady, "Bereit"), (Glyph::Language, "Sprache"),
    (Glyph::Server, "Server"), (Glyph::Overview, "Übersicht"), (Glyph::Lock, "Sperren"), (Glyph::Connect, "Verbinden"), (Glyph::Disconnect, "Trennen"),
    (Glyph::Logbook, "Logbuch"), (Glyph::Chart, "Serverlog"), (Glyph::Camera, "Screenshot"), (Glyph::Image, "Bild"), (Glyph::TabSwap, "Tabwechsel"),
    (Glyph::Pin, "Anheften"), (Glyph::Close, "Schließen"), (Glyph::ChevronDown, "Aufklappen"), (Glyph::Check, "OK"), (Glyph::Cancel, "Abbrechen"),
    (Glyph::Save, "Speichern"), (Glyph::New, "Neu"), (Glyph::Edit, "Bearbeiten"), (Glyph::Delete, "Löschen"), (Glyph::Trash, "Papierkorb"), (Glyph::Copy, "Kopieren"),
    (Glyph::Refresh, "Aktualisieren"), (Glyph::User, "Person"), (Glyph::Users, "Benutzer"), (Glyph::Info, "Info"), (Glyph::Error, "Fehler"),
    (Glyph::Warning, "Warnung"), (Glyph::Help, "Hilfe"), (Glyph::Plugin, "Plugin"), (Glyph::Key, "Schlüssel"), (Glyph::SshKey, "SSH-Schlüssel"), (Glyph::Database, "Datenbank"),
    (Glyph::Wrench, "Einstellungen"), (Glyph::Exit, "Beenden"), (Glyph::ArrowUp, "Nach oben"), (Glyph::ArrowDown, "Nach unten"), (Glyph::ArrowLeft, "Zurück"), (Glyph::ArrowRight, "Vor"), (Glyph::Palette, "Farbe"),
    (Glyph::Wol, "Wake on LAN"), (Glyph::Drive, "Laufwerk"), (Glyph::Shield, "Schild"), (Glyph::Keyboard, "Tastatur"), (Glyph::Certificate, "Anmeldedaten"),
    (Glyph::Open, "Öffnen"), (Glyph::Clear, "Leeren"), (Glyph::Add, "Hinzufügen"), (Glyph::Remove, "Entfernen"), (Glyph::Bold, "Fett"),
    (Glyph::Italic, "Kursiv"), (Glyph::Underline, "Unterstrichen"), (Glyph::Mail, "Mail"), (Glyph::News, "News"), (Glyph::Star, "Favoriten"), (Glyph::RustDesk, "RustDesk"), (Glyph::RemoteHelp, "Remotehilfe"),
    (Glyph::History, "Änderungsprotokoll"), (Glyph::Sftp, "SFTP"), (Glyph::Transfer, "FTP, Dateien"), (Glyph::WebDav, "WebDAV"), (Glyph::Pause, "Anhalten"), (Glyph::FolderUp, "Ordner darüber"), (Glyph::Undo, "Rückgängig"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_colors_are_system_icons() {
        let v = folder_colors();
        assert_eq!(v.len(), 47, "48 Grundfarben, eine doppelt");
        for (id, [r, g, b]) in &v {
            assert_eq!(system_glyph(id), Some(Glyph::FolderRgb(*r, *g, *b)), "{id}");
            assert_eq!(system_glyph(&id.to_lowercase()), Some(Glyph::FolderRgb(*r, *g, *b)));
        }
        let mut ids: Vec<&String> = v.iter().map(|(id, _)| id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 47);
        // Der gelbe Standardordner bleibt, Farben außerhalb der Palette sind kein Systemicon
        assert_eq!(system_glyph(ICON_FOLDER), Some(Glyph::Folder));
        assert_eq!(system_glyph(&folder_color_id([1, 2, 3])), None);
        assert_eq!(system_glyph("F01DE5C0-C010-4000-8000-000000ZZ8080"), None);
    }

    #[test]
    fn dark_folders_keep_a_visible_edge() {
        let (_, _, edge) = folder_shades(Color32::BLACK, true);
        assert!(edge.r() > 0x60, "{edge:?}");
        let (_, tab, edge) = folder_shades(Color32::WHITE, false);
        assert!(edge.r() < 0xb0 && tab.r() < 0xff, "{edge:?} {tab:?}");
    }

    /// Bogen aller Symbole zum Ansehen, hell und dunkel in 16 Pixeln. Ziel: `REMOTEJECT_ICON_SHEET=<png>`.
    #[test]
    #[ignore = "schreibt ein Bild"]
    fn icon_sheet() {
        let path = std::env::var("REMOTEJECT_ICON_SHEET").expect("REMOTEJECT_ICON_SHEET");
        const COLS: usize = 6;
        let (cw, ch) = (134.0, 24.0);
        let size = [(cw * COLS as f32) as usize, (ch * ALL.len().div_ceil(COLS) as f32) as usize];
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(size[0] as f32, size[1] as f32))), ..Default::default() };
        let mut r = frameject::render::Renderer::new();
        let mut frame = frameject::render::Frame::new(size[0], size[1]);
        for _ in 0..2 {
            let mut out = ctx.run_ui(input.clone(), |ui| {
                let p = ui.ctx().layer_painter(egui::LayerId::background());
                p.rect_filled(ui.ctx().content_rect(), 0.0, Color32::WHITE);
                for (i, (g, name)) in ALL.iter().enumerate() {
                    let o = pos2((i % COLS) as f32 * cw, (i / COLS) as f32 * ch);
                    p.rect_filled(Rect::from_min_size(o + vec2(24.0, 0.0), vec2(24.0, ch)), 0.0, c(0x1e, 0x20, 0x24));
                    paint(&p, Rect::from_min_size(o + vec2(4.0, 4.0), glyph_size()), *g, false);
                    paint(&p, Rect::from_min_size(o + vec2(28.0, 4.0), glyph_size()), *g, true);
                    p.text(o + vec2(53.0, ch / 2.0), egui::Align2::LEFT_CENTER, *name, egui::FontId::proportional(12.0), Color32::BLACK);
                }
            });
            let prims = ctx.tessellate(std::mem::take(&mut out.shapes), 1.0);
            r.render(&mut frame, &prims, &out.textures_delta, 1.0);
            out.textures_delta.clear();
        }
        let px: Vec<u8> = frame.pixels.iter().flat_map(|[b, g, r, a]| [*r, *g, *b, *a]).collect();
        image::save_buffer(path, &px, size[0] as u32, size[1] as u32, image::ColorType::Rgba8).unwrap();
    }
}
