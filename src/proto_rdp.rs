//! RDP über den Windows-Remotedesktopclient (mstsc.exe) mit erzeugter .rdp-Datei, nur noch für
//! das, was das eingebettete Steuerelement (`rdp_ax`) nicht kann: mehrere Monitore, RemoteApp,
//! Kamera- und USB-Umleitung. Das eigene Fenster läuft über das Steuerelement (`rdp_window`).
//! Seit April 2026 warnt Windows bei jeder nicht signierten .rdp-Datei ("Unbekannte
//! Remoteverbindung") und schaltet die Umleitungen ab.

use crate::model::{GatewayMode, RdpDisplay, RdpSettings, Where3};

pub struct RdpTarget<'a> {
    pub host: &'a str,
    pub port: u16,
    pub username: &'a str,
    pub domain: &'a str,
    /// Größe des Tabs in physischen Pixeln (für eingebettete Anzeige).
    pub tab_size: (i32, i32),
    pub auto_reconnect: bool,
    /// Skalierung an die Gegenstelle weitergeben
    pub high_dpi: bool,
    /// System-DPI (96 = 100 %)
    pub dpi: u32,
    /// Größe des Primärbildschirms in Pixeln (Vollbild)
    pub primary_screen: (i32, i32),
}

/// DesktopScaleFactor und DeviceScaleFactor zur DPI eines Monitors: Skalierung in Prozent (144 dpi
/// = 150), erlaubt sind 100 bis 500. Für den Gerätefaktor gibt es nur 100, 140 und 180.
pub fn scale_factors(dpi: u32) -> (u32, u32) {
    let desktop = ((dpi * 100 + 48) / 96).clamp(100, 500);
    let device = match desktop {
        0..=124 => 100,
        125..=199 => 140,
        _ => 180,
    };
    (desktop, device)
}

/// Benutzer "Windows-Benutzer" bedeutet: angemeldetes Windows-Konto verwenden.
pub fn is_windows_user(user: &str) -> bool {
    user.trim().is_empty() || user.eq_ignore_ascii_case("Windows-Benutzer") || user.eq_ignore_ascii_case("Windows user")
}

pub fn full_user(user: &str, domain: &str) -> String {
    if domain.trim().is_empty() || user.contains('\\') || user.contains('@') {
        user.to_string()
    } else {
        format!("{domain}\\{user}")
    }
}

/// Erzeugt den Inhalt einer .rdp-Datei.
/// Dynamische Auflösung in der .rdp-Datei für mstsc.exe: im Tab und in den Vollbildmodi.
pub fn mstsc_dynamic(s: &RdpSettings) -> bool {
    s.dynamic_resolution && matches!(s.display, RdpDisplay::Tab | RdpDisplay::Fullscreen | RdpDisplay::FullscreenNative | RdpDisplay::FullscreenAll | RdpDisplay::FullscreenMulti)
}

pub fn build_rdp_file(s: &RdpSettings, t: &RdpTarget) -> String {
    let mut lines: Vec<String> = Vec::new();
    // Je Einstellung eine Zeile: ein Umbruch im Wert (Server aus Import oder Datenbank) wäre sonst eine
    // weitere Einstellung
    let mut put = |k: &str, v: String| lines.push(format!("{k}:{}", v.replace(['\r', '\n'], "")));
    let host = if t.port != 3389 && t.port != 0 { format!("{}:{}", t.host, t.port) } else { t.host.to_string() };
    put("full address", format!("s:{host}"));
    // Fenstergröße je Modus: Tab = Tabgröße, Fenster = Auflösung + 3 px
    // Breite, Vollbild = Primärbildschirm (auch der erste von mehreren Monitoren), über alle
    // Monitore gespannt = ein übergreifender Desktop
    // (Auflösung ungültig oder leer: 800x600)
    let res = parse_resolution(&s.resolution).unwrap_or((800, 600));
    let (w, h) = match s.display {
        RdpDisplay::Tab => t.tab_size,
        RdpDisplay::Window | RdpDisplay::WindowMstsc => (res.0 + 3, res.1),
        RdpDisplay::Fullscreen | RdpDisplay::FullscreenNative | RdpDisplay::FullscreenMulti => t.primary_screen,
        _ => res,
    };
    let fullscreen = matches!(s.display, RdpDisplay::Fullscreen | RdpDisplay::FullscreenAll | RdpDisplay::FullscreenNative | RdpDisplay::FullscreenMulti);
    put("screen mode id", format!("i:{}", if fullscreen { 2 } else { 1 }));
    if s.display != RdpDisplay::FullscreenAll {
        put("desktopwidth", format!("i:{}", w.max(200)));
        put("desktopheight", format!("i:{}", h.max(200)));
    }
    // Neu: jeder Monitor ein eigener am Server; über alle gespannt "Alle Monitore"
    put("use multimon", format!("i:{}", (s.display == RdpDisplay::FullscreenMulti) as u8));
    put("span monitors", format!("i:{}", (s.display == RdpDisplay::FullscreenAll) as u8));
    put("session bpp", format!("i:{}", if s.color_depth == 0 { 32 } else { s.color_depth }));
    // SmartSizing gilt in jedem Fenstermodus; dynamische Auflösung hat Vorrang
    let dynamic = mstsc_dynamic(s);
    put("smart sizing", format!("i:{}", (s.smart_sizing && !dynamic) as u8));
    put("dynamic resolution", format!("i:{}", dynamic as u8));
    if t.high_dpi {
        let (desk, dev) = scale_factors(t.dpi);
        put("desktopscalefactor", format!("i:{desk}"));
        put("devicescalefactor", format!("i:{dev}"));
    }
    put("compression", format!("i:{}", (!s.disable_compression) as u8));
    put("keyboardhook", format!("i:{}", match s.keyboard_hook { Where3::Local => 0, Where3::Remote => 1, Where3::Third => 2 }));
    put("audiomode", format!("i:{}", match s.sound { Where3::Local => 0, Where3::Remote => 1, Where3::Third => 2 }));
    put("audiocapturemode", format!("i:{}", s.audio_capture as u8));
    put("videoplaybackmode", "i:1".into());
    put("connection type", format!("i:{}", if s.auto_detect_quality { 7 } else { 6 }));
    put("networkautodetect", format!("i:{}", s.auto_detect_quality as u8));
    put("bandwidthautodetect", "i:1".into());
    put("displayconnectionbar", "i:1".into());
    put("disable wallpaper", format!("i:{}", (!s.background) as u8));
    put("allow font smoothing", format!("i:{}", s.font_smoothing as u8));
    // Bit 0x100 (Desktopgestaltung) bleibt aus
    put("allow desktop composition", "i:0".into());
    put("disable full window drag", format!("i:{}", (!s.show_drag_contents) as u8));
    put("disable menu anims", format!("i:{}", (!s.menu_animations) as u8));
    put("disable themes", format!("i:{}", (!s.themes) as u8));
    put("disable cursor setting", "i:0".into());
    put("bitmapcachepersistenable", format!("i:{}", s.bitmap_caching as u8));
    put("redirectclipboard", format!("i:{}", s.clipboard as u8));
    put("redirectprinters", format!("i:{}", s.printers as u8));
    put("redirectcomports", format!("i:{}", s.com_ports as u8));
    put("redirectsmartcards", format!("i:{}", s.smartcards as u8));
    put("redirectwebauthn", format!("i:{}", s.webauthn as u8));
    put("redirectposdevices", "i:0".into());
    if s.all_drives {
        put("drivestoredirect", "s:*".into());
    } else if !s.drives.is_empty() {
        let list: Vec<String> = s.drives.iter().map(|d| d.trim_end_matches('\\').to_string()).collect();
        put("drivestoredirect", format!("s:{}", list.join(";")));
    } else {
        put("drivestoredirect", "s:".into());
    }
    if s.pnp_devices {
        put("devicestoredirect", "s:*".into());
    }
    if s.usb_devices {
        put("usbdevicestoredirect", "s:*".into());
    }
    if s.cameras {
        put("camerastoredirect", "s:*".into());
    }
    put("administrative session", format!("i:{}", s.console as u8));
    put("autoreconnection enabled", format!("i:{}", t.auto_reconnect as u8));
    put("authentication level", format!("i:{}", match s.server_auth { 1 => 1, 2 => 2, _ => 0 }));
    put("enablecredsspsupport", format!("i:{}", (!s.disable_nla) as u8));
    put("enablerdsaadauth", format!("i:{}", s.entra_auth as u8));
    put("restricted administration mode", format!("i:{}", s.restricted_admin as u8));
    put("remote credential guard", format!("i:{}", s.remote_guard as u8));
    if s.restricted_admin || s.remote_guard {
        put("disableconnectionsharing", "i:1".into());
    }
    put("negotiate security layer", "i:1".into());
    put("prompt for credentials", "i:0".into());
    put("promptcredentialonce", "i:1".into());
    // RDS-Sammlung: der Broker leitet auf einen Server der Sammlung um; die Umleitung auf dessen Namen
    // gehört dazu (so schreiben es auch die .rdp-Dateien des RDS-Webzugriffs)
    let lb = s.load_balance();
    put("use redirection server name", format!("i:{}", !lb.is_empty() as u8));
    if !lb.is_empty() {
        put("loadbalanceinfo", format!("s:{lb}"));
    }
    put("allow udp transport", format!("i:{}", s.udp_transport as u8));
    // Gateway
    match s.gateway {
        GatewayMode::None => {
            put("gatewayusagemethod", "i:0".into());
            put("gatewayprofileusagemethod", "i:1".into());
        }
        // Automatisch: 2 mit Umgehung für lokale Adressen, sonst 3
        GatewayMode::Auto => {
            if !s.gateway_server.trim().is_empty() {
                put("gatewayhostname", format!("s:{}", s.gateway_server));
            }
            put("gatewayusagemethod", format!("i:{}", if s.gateway_bypass_local { 2 } else { 3 }));
            put("gatewayprofileusagemethod", "i:1".into());
        }
        // Angegeben: immer 1, die Umgehung wird nur gespeichert
        GatewayMode::Specified => {
            put("gatewayhostname", format!("s:{}", s.gateway_server));
            put("gatewayusagemethod", "i:1".into());
            put("gatewayprofileusagemethod", "i:1".into());
            put("gatewaycredentialssource", "i:4".into());
            put("promptcredentialonce", format!("i:{}", (!s.gateway_own_creds) as u8));
        }
    }
    // Programmstart / RemoteApp
    if s.remoteapp && !s.remoteapp_program.trim().is_empty() {
        put("remoteapplicationmode", "i:1".into());
        put("remoteapplicationprogram", format!("s:{}", s.remoteapp_program));
        put("remoteapplicationname", format!("s:{}", s.remoteapp_program));
        if !s.remoteapp_args.is_empty() {
            put("remoteapplicationcmdline", format!("s:{}", s.remoteapp_args));
        }
    } else if s.start_program_enabled && !s.start_program.trim().is_empty() {
        put("alternate shell", format!("s:{}", s.start_program));
        put("shell working directory", format!("s:{}", s.start_dir));
    }
    if !s.keyboard_layout.is_empty() {
        put("keyboardlayout", format!("s:{}", s.keyboard_layout));
    }
    if !is_windows_user(t.username) {
        put("username", format!("s:{}", full_user(t.username, t.domain)));
    }
    lines.join("\r\n") + "\r\n"
}

pub fn parse_resolution(s: &str) -> Option<(i32, i32)> {
    let (a, b) = s.split_once(['x', 'X', '*'])?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

pub const RESOLUTIONS: [&str; 20] = [
    "640x480", "800x600", "1024x768", "1152x864", "1280x800", "1280x1024", "1440x900", "1400x1050", "1600x1024", "1600x1200",
    "1600x1280", "1680x1050", "1900x1200", "1920x1080", "1920x1200", "2048x1536", "2560x1440", "2560x2048", "3200x2400", "3840x2400",
];

/// Tastaturlayouts für "Tastaturlayout" (KLID wie in der .rdp-Datei).
pub const KEYBOARD_LAYOUTS: &[(&str, &str, &str)] = &[
    ("", "Keine Vorauswahl", "No preselection"),
    ("00000407", "Deutsch (Deutschland)", "German (Germany)"),
    ("00000807", "Deutsch (Schweiz)", "German (Switzerland)"),
    ("00000c07", "Deutsch (Österreich)", "German (Austria)"),
    ("00000409", "Englisch (USA)", "English (United States)"),
    ("00000809", "Englisch (Großbritannien)", "English (United Kingdom)"),
    ("0000040c", "Französisch (Frankreich)", "French (France)"),
    ("0000080c", "Französisch (Belgien)", "French (Belgium)"),
    ("00000410", "Italienisch", "Italian"),
    ("0000040a", "Spanisch", "Spanish"),
    ("00000413", "Niederländisch", "Dutch"),
    ("00000415", "Polnisch", "Polish"),
    ("00000419", "Russisch", "Russian"),
    ("00000406", "Dänisch", "Danish"),
    ("0000041d", "Schwedisch", "Swedish"),
    ("00000414", "Norwegisch", "Norwegian"),
    ("0000040b", "Finnisch", "Finnish"),
    ("00000405", "Tschechisch", "Czech"),
    ("00000416", "Portugiesisch (Brasilien)", "Portuguese (Brazil)"),
    ("00000816", "Portugiesisch (Portugal)", "Portuguese (Portugal)"),
    ("0000041f", "Türkisch", "Turkish"),
    ("00000411", "Japanisch", "Japanese"),
];

/// Pfad zu mstsc.exe.
pub fn mstsc_path() -> String {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let p = std::path::Path::new(&windir).join("System32").join("mstsc.exe");
    p.display().to_string()
}

/// Hyper-V-Konsole einer VM (vmconnect.exe <Host> <VM>).
pub fn vmconnect_path() -> String {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    std::path::Path::new(&windir).join("System32").join("vmconnect.exe").display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RDS-Sammlung: `loadbalanceinfo` samt Umleitung auf den Servernamen, nur wenn eingetragen; ein
    /// Umbruch darin schmuggelt keine weitere Zeile in die Datei.
    #[test]
    fn load_balance_info_in_file() {
        let t = RdpTarget { host: "broker", port: 3389, username: "", domain: "", tab_size: (800, 600), auto_reconnect: true, high_dpi: false, dpi: 96, primary_screen: (1920, 1080) };
        let mut s = RdpSettings::default();
        let f = build_rdp_file(&s, &t);
        assert!(!f.contains("loadbalanceinfo") && f.contains("use redirection server name:i:0\r\n"));
        let f = build_rdp_file(&s, &RdpTarget { host: "srv\r\nalternate shell:s:x", ..t });
        assert!(!f.contains("\r\nalternate shell"), "Umbruch im Servernamen: {f}");
        let t = RdpTarget { host: "broker", port: 3389, username: "", domain: "", tab_size: (800, 600), auto_reconnect: true, high_dpi: false, dpi: 96, primary_screen: (1920, 1080) };
        s.load_balance_info = " tsv://MS Terminal Services Plugin.1.Buero\r\nalternate shell:s:x ".into();
        let f = build_rdp_file(&s, &t);
        assert!(f.contains("loadbalanceinfo:s:tsv://MS Terminal Services Plugin.1.Bueroalternate shell:s:x\r\n"), "{f}");
        assert!(f.contains("use redirection server name:i:1\r\n") && !f.contains("\r\nalternate shell"));
    }

    #[test]
    fn scale_factors_follow_dpi() {
        let got: Vec<_> = [0, 96, 120, 144, 168, 192, 240, 960].into_iter().map(scale_factors).collect();
        assert_eq!(got, [(100, 100), (100, 100), (125, 140), (150, 140), (175, 140), (200, 180), (250, 180), (500, 180)]);
    }

    #[test]
    fn window_mstsc_writes_windowed_file() {
        let s = RdpSettings { display: RdpDisplay::WindowMstsc, resolution: "1600x900".into(), dynamic_resolution: true, ..Default::default() };
        let t = RdpTarget { host: "rdpm-test.invalid", port: 3389, username: "", domain: "", tab_size: (1000, 700), auto_reconnect: false, high_dpi: false, dpi: 96, primary_screen: (1920, 1080) };
        let f = build_rdp_file(&s, &t);
        for want in ["screen mode id:i:1", "desktopwidth:i:1603", "desktopheight:i:900", "dynamic resolution:i:0"] {
            assert!(f.lines().any(|l| l == want), "{want} fehlt in:\n{f}");
        }
    }

    fn target() -> RdpTarget<'static> {
        RdpTarget { host: "rdpm-test.invalid", port: 3389, username: "", domain: "", tab_size: (1000, 700), auto_reconnect: false, high_dpi: false, dpi: 96, primary_screen: (1920, 1080) }
    }

    /// Mehrere Monitore: jeder lokale Monitor ein eigener am Server, nicht gespannt
    #[test]
    fn fullscreen_multi_writes_multimon() {
        let s = RdpSettings { display: RdpDisplay::FullscreenMulti, ..Default::default() };
        let f = build_rdp_file(&s, &target());
        for want in ["screen mode id:i:2", "use multimon:i:1", "span monitors:i:0", "desktopwidth:i:1920", "desktopheight:i:1080"] {
            assert!(f.lines().any(|l| l == want), "{want} fehlt in:\n{f}");
        }
    }

    /// Eine Art aus einer neueren Fassung macht die Einstellung nicht unlesbar: sie wird zu Tab,
    /// der Rest (Gateway, Umleitungen) bleibt erhalten
    #[test]
    fn unknown_display_falls_back_to_tab() {
        let json = r#"{"id":"s1","name":"Gruppe","is_group":true,"protocol":"Rdp","data":{"Rdp":{"display":"FullscreenKommtNoch","port":3390,"clipboard":false,"gateway":"Specified","gateway_server":"gw.invalid"}}}"#;
        let p: crate::model::SettingProfile = serde_json::from_str(json).expect("lesbar trotz unbekannter Art");
        let crate::model::ProtoSettings::Rdp(r) = p.data else { panic!("RDP erwartet") };
        assert_eq!(r.display, RdpDisplay::Tab);
        assert_eq!((r.port, r.clipboard, r.gateway_server.as_str()), (3390, false, "gw.invalid"));
        for a in RdpDisplay::ALL {
            let v = serde_json::to_value(a).unwrap();
            assert_eq!(v, a.name(), "geschrieben wird der Name");
            assert_eq!(serde_json::from_value::<RdpDisplay>(v).unwrap(), a, "{a:?} kommt gleich zurück");
        }
    }

    /// Über alle Monitore gespannt: ein Desktop über alle, ohne Mehrfachmonitor
    #[test]
    fn fullscreen_all_writes_span() {
        let s = RdpSettings { display: RdpDisplay::FullscreenAll, ..Default::default() };
        let f = build_rdp_file(&s, &target());
        for want in ["screen mode id:i:2", "use multimon:i:0", "span monitors:i:1"] {
            assert!(f.lines().any(|l| l == want), "{want} fehlt in:\n{f}");
        }
        assert!(!f.contains("desktopwidth"), "{f}");
    }

    /// Die anderen Arten schreiben weder Mehrfachmonitor noch Spannen
    #[test]
    fn other_types_single_monitor() {
        for d in [RdpDisplay::Tab, RdpDisplay::Fullscreen, RdpDisplay::FullscreenNative, RdpDisplay::WindowMstsc] {
            let s = RdpSettings { display: d, ..Default::default() };
            let f = build_rdp_file(&s, &target());
            for want in ["use multimon:i:0", "span monitors:i:0"] {
                assert!(f.lines().any(|l| l == want), "{d:?}: {want} fehlt in:\n{f}");
            }
        }
    }

    /// Ein altes `"multimon": true` in gespeicherten Einstellungen liest sich ohne Fehler und fällt weg
    #[test]
    fn old_multimon_flag_is_ignored() {
        let s: RdpSettings = serde_json::from_str(r#"{"display":"Fullscreen","multimon":true,"resolution":"800x600"}"#).expect("liest sich");
        assert_eq!((s.display, s.resolution.as_str()), (RdpDisplay::Fullscreen, "800x600"));
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("multimon").is_none(), "{v}");
    }
}
