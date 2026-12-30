//! Standardwerte der AppSettings.

pub const APP_DEFAULTS: &[(&str, &str)] = &[
    ("ConnectionTreeState", "DockLeft"),
    ("ReconnectTime", "10"),
    ("SortConnections", "0"),
    ("RestoreFolderState", "True"),
    ("RemindFileAssociation", "False"),
    ("ShowToolbar", "True"),
    ("DefaultProtocol", "604b598c-a359-4cd0-81fd-96298abb962d"),
    ("StartOpenConnections", "Ask"),
    ("WarnLogoff", "False"),
    ("ShowStatusStrip", "True"),
    ("LogLvl", "Info"),
    ("TreeSortingMode", "AlphabeticSorting"),
    ("AllowMultiConnections", "False"),
    ("LogOverrideTime", "5"),
    ("Design", "ProfessionalSystem"),
    ("Look", ""),
    // Leisten mit Verlauf
    ("Gloss", "True"),
    // Ansicht > Schriftgröße in Prozent
    ("TextSize", "100"),
    // leer: Sprache von Windows
    ("Language", ""),
    ("MinimizeToTray", "False"),
    ("ShowOverviewInTree", "False"),
    ("InfoPanelPosition", "Bottom"),
    ("UseTrayIcon", "False"),
    ("ShowOverviewOnStart", "False"),
    ("WarningOnClose", "False"),
    ("AutoBackupFileCount", "-1"),
    ("AutoBackupPath", ""),
    ("AutoBackup", "False"),
    ("QuickConnectType", "00000000-0000-0000-0000-000000000000"),
    ("QuickConnectSettings", "00000000-0000-0000-0000-000000000000"),
    ("QuickConnectCredentials", "00000000-0000-0000-0000-000000000000"),
    ("QuickConnectLabel", "[QC] - "),
    ("QuickConnectHistory", ""),
    ("ShowRequirementsCheck", "True"),
    ("AutoIdleLock", "False"),
    ("AutoLockIdleTime", "1"),
    ("ShowSessionHelp", "True"),
    ("ShowTargetInTree", "False"),
    // Werkzeugleiste ab Werk: Suche, Neue Verbindung, Neuer Ordner, Übersicht,
    // Sperren, OTP, SSH-Schlüssel, Einstellungen, Logbuch, Serverlog, Screenshot; der Rest einschaltbar
    // über Toolbar anpassen. Reihenfolge: `mainui::TOOLBAR_KEYS`
    ("ToolbarQuickConnect", "False"),
    ("ToolbarOtp", "True"),
    ("ToolbarSshKeys", "True"),
    ("ToolbarSearch", "True"),
    ("ToolbarNewConnection", "True"),
    ("ToolbarOverview", "True"),
    ("ToolbarLock", "True"),
    ("ToolbarOptions", "True"),
    // Selten gebraucht: ab Werk aus, einschaltbar über Toolbar anpassen
    ("ToolbarUsers", "False"),
    ("ToolbarSettings", "False"),
    ("ToolbarCredentials", "False"),
    ("ToolbarLog", "True"),
    ("ToolbarSrvLog", "True"),
    // Erscheint nur bei Administratoren
    ("ToolbarAudit", "False"),
    ("ToolbarTabSwap", "False"),
    // Text neben den Symbolen, Größe (`frameject::toolbar::Size`)
    ("ToolbarLabels", "True"),
    ("ToolbarSize", "Small"),
    ("ToolbarPlugins", ""),
    ("MainToolbar", "True"),
    ("ScreenshotName", "{ConnectionName}_{Day}_{Month}_{Year}_{Hour}_{Minute}_{Second}"),
    ("ToolbarScreenshot", "True"),
    ("AllowEditOpenConn", "False"),
    ("PingIpv4", "False"),
    ("TabSwapTime", "30"),
    ("TabNamePrefix", "NoPrefix"),
    ("AllowEndUserDocking", "True"),
    ("SearchDescription", "False"),
    ("SearchAdditionData", "False"),
    ("ShowActiveConnInTitle", "False"),
    // Ansicht > Schriftart (`frameject::fonts::UI_FONTS`)
    ("UiFont", frameject::fonts::JOST),
    ("TreeFont", ""),
    ("ToolbarNewFolder", "True"),
    // Ansicht > Menü in der Titelleiste
    ("MenuInTitleBar", "True"),
    // Ansicht > Nur ein Menüknopf
    ("SingleMenuButton", "False"),
    // Schloss neben den Fensterknöpfen: Größe des Hauptfensters gesperrt
    ("LockWindowSize", "False"),
    // Ansicht > Auflösung der Sitzung: rechts in der Menüzeile
    ("ShowResolution", "True"),
    // Reihenfolge der Abschnitte im Baum (`sections`), leer: noch nie verschoben, dann gelten die Schalter ...Position
    ("TreeSections", ""),
    // Ansicht > Favoriten, Persönlicher Bereich, RustDesk und Remotehilfe: angezeigt?
    ("ShowFavorites", "True"),
    ("FavoritesPosition", "Top"),
    ("ShowPersonal", "True"),
    ("PersonalPosition", "Top"),
    // Ab Werk aus: braucht einen eigenen Token
    ("ShowRustDesk", "False"),
    ("RustDeskPosition", "Top"),
    // Ab Werk aus: braucht eine OU aus den Datenbank-Einstellungen
    ("ShowRemoteHelp", "False"),
    ("RemoteHelpPosition", "Top"),
    // Pfad zu rustdesk.exe auf diesem PC, leer = Standardordner
    ("RustDeskPath", ""),
];

/// Standard-Zielordner für Screenshots: Bilder\Remoteject\Screenshots
/// (Bilder = Known Folder "Pictures").
pub fn default_screenshot_dir() -> String {
    let base = crate::winutil::pictures_dir().unwrap_or_else(|| std::path::Path::new(&std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into())).join("Pictures"));
    // Wer schon Bilder unter dem alten Namen hat, sammelt dort weiter
    let old = crate::edition::FORMER.map(|(name, _)| base.join(name).join("Screenshots")).filter(|d| d.is_dir());
    old.unwrap_or_else(|| base.join("Remoteject").join("Screenshots")).display().to_string()
}

/// Platzhalter für den Dateinamen (Optionen > Einstellungen > Screenshot > Einfügen).
pub const SCREENSHOT_PLACEHOLDERS: [&str; 7] = ["{ConnectionName}", "{Day}", "{Month}", "{Year}", "{Hour}", "{Minute}", "{Second}"];

/// `name.ext` im Ordner, oder mit angehängter Nummer, wenn es das schon gibt.
pub fn free_path(dir: &std::path::Path, name: &str, ext: &str) -> std::path::PathBuf {
    let first = dir.join(format!("{name}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..10_000).map(|i| dir.join(format!("{name} ({i}).{ext}"))).find(|p| !p.exists()).unwrap_or(first)
}

pub fn screenshot_name(template: &str, conn_name: &str) -> String {
    let now = chrono::Local::now();
    let t = if template.trim().is_empty() { APP_DEFAULTS.iter().find(|(k, _)| *k == "ScreenshotName").map(|(_, v)| *v).unwrap_or("") } else { template };
    let safe: String = conn_name.chars().map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    t.replace("{ConnectionName}", &safe)
        .replace("{Day}", &now.format("%d").to_string())
        .replace("{Month}", &now.format("%m").to_string())
        .replace("{Year}", &now.format("%Y").to_string())
        // 12-Stunden-Format "hh"
        .replace("{Hour}", &now.format("%I").to_string())
        .replace("{Minute}", &now.format("%M").to_string())
        .replace("{Second}", &now.format("%S").to_string())
        .replace("{Millisecond}", &now.format("%3f").to_string())
}
