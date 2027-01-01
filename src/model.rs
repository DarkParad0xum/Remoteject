//! Datenmodell. Die Einstellungsobjekte liegen als JSON in den BLOB-Spalten.

use serde::{Deserialize, Serialize};

pub const ROOT_FOLDER: &str = "11111111-1111-1111-1111-111111111111";
pub const ROOT_PARENT: &str = "BB2CE2C3-8E17-40DE-A3B8-19E59FD1BC68";
/// Name des Wurzelordners in jeder neuen Datenbank
pub const ROOT_NAME: &str = "Verbindungen";

/// Bereich ab Werk für Zugangsdaten und Einstellungen (`scope`): die Wurzel.
pub fn root_scope() -> String {
    ROOT_FOLDER.to_string()
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string().to_uppercase()
}

pub fn same_id(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Hash, PartialOrd, Ord)]
pub enum Protocol {
    ExtApp,
    Putty,
    Rdp,
    Vnc,
    Web,
    /// Dateitransfer über SSH. Heißt in der Datenbank weiter "Transfer": bis 1.6.5 war das die eine Art
    /// für alle drei, so sehen ältere Programme SFTP und alte Einträge erscheinen als SFTP.
    #[serde(rename = "Transfer")]
    Sftp,
    /// Dateitransfer über FTP, mit und ohne TLS. Ältere Programme kennen Ftp und WebDav nicht und zeigen
    /// solche Einträge nicht an, alles andere bleibt dort sichtbar (`dbfile::store::rows`).
    Ftp,
    /// Dateitransfer über WebDAV, HTTPS oder HTTP
    WebDav,
}

impl Protocol {
    pub const ALL: [Protocol; 8] = [Protocol::ExtApp, Protocol::Putty, Protocol::Rdp, Protocol::Vnc, Protocol::Web, Protocol::Sftp, Protocol::Ftp, Protocol::WebDav];

    pub fn guid(self) -> &'static str {
        match self {
            Protocol::Rdp => "604B598C-A359-4CD0-81FD-96298ABB962D",
            Protocol::Putty => "4CB65FA2-506E-4E3F-93E5-AB7A16F79397",
            Protocol::Vnc => "BEC8FD2B-680F-446D-9CF9-DED005C41F8E",
            Protocol::Web => "8FC21DE3-EA31-4125-97F7-E191BA32EE9B",
            Protocol::ExtApp => "ACC5553A-3334-40FF-AD95-1AE7D4F931A5",
            Protocol::Sftp => "6C1F0B52-7C0E-4B52-9B0E-2D7A5E1F9C34",
            Protocol::Ftp => "887BA6C4-2B5E-4A58-AABB-44F76C324DCD",
            Protocol::WebDav => "5CAE48E4-0456-4A52-9310-0C8BAE7F1808",
        }
    }

    pub fn from_guid(g: &str) -> Option<Protocol> {
        Protocol::ALL.into_iter().find(|p| same_id(p.guid(), g))
    }

    /// Schlüssel für die Übersetzung des Anzeigenamens.
    pub fn label_key(self) -> &'static str {
        match self {
            Protocol::Rdp => "proto.rdp",
            Protocol::Putty => "proto.putty",
            Protocol::Vnc => "proto.vnc",
            Protocol::Web => "proto.web",
            Protocol::ExtApp => "proto.extapp",
            Protocol::Sftp => "proto.sftp",
            Protocol::Ftp => "proto.ftp",
            Protocol::WebDav => "proto.webdav",
        }
    }

    /// Dateitransfer: dieselbe Ansicht und dieselben Einstellungen (`TransferSettings`)
    pub fn is_transfer(self) -> bool {
        matches!(self, Protocol::Sftp | Protocol::Ftp | Protocol::WebDav)
    }

    pub fn default_port(self) -> u16 {
        match self {
            Protocol::Rdp => 3389,
            Protocol::Putty => 22,
            Protocol::Vnc => 5900,
            Protocol::Web => 443,
            Protocol::ExtApp => 0,
            Protocol::Sftp => TransferProto::Sftp.default_port(),
            Protocol::Ftp => TransferProto::Ftpes.default_port(),
            Protocol::WebDav => TransferProto::WebDavs.default_port(),
        }
    }
}

// ---------------------------------------------------------------------------
// Ordner und Verbindungen
//
// Folder, Connection, Credential, SettingProfile, ExtApp, KeySequence und IconRow liegen als JSON
// in der Datenbankdatei (`dbfile::store`). Neue Felder dort mit `#[serde(default)]`, sonst lassen sich
// vorhandene Datenbankdateien nicht mehr lesen.

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct NameValue {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Folder {
    pub id: String,
    pub name: String,
    pub parent: String,
    pub sorting: i64,
    pub icon: String,
    pub color: i64,
    pub expanded: bool,
    pub deleted: bool,
    pub description: String,
    pub description_ex: String,
    pub extra: Vec<NameValue>,
    pub credentials: Vec<String>,
    pub settings: Vec<String>,
    pub apps_before: Vec<i64>,
    pub apps_after: Vec<i64>,
    /// Übernommener persönlicher Bereich (Notfallschlüssel): die Vererbung endet an diesem Ordner
    /// (`App::inherit_chain`)
    #[serde(default)]
    pub taken_over: bool,
}

impl Folder {
    /// Name für die Anzeige. Der Wurzelordner heißt in der Datenbank immer `ROOT_NAME`, solange ihn niemand umbenennt.
    pub fn title(&self) -> &str {
        if self.name == ROOT_NAME && same_id(&self.id, ROOT_FOLDER) { crate::i18n::t("Verbindungen", "Connections") } else { &self.name }
    }

    pub fn new(parent: &str, name: &str) -> Self {
        Folder {
            id: new_id(),
            name: name.to_string(),
            parent: parent.to_string(),
            sorting: 0,
            icon: crate::icons::ICON_FOLDER.to_string(),
            color: COLOR_BLACK,
            expanded: true,
            deleted: false,
            description: String::new(),
            description_ex: String::new(),
            extra: Vec::new(),
            credentials: Vec::new(),
            settings: Vec::new(),
            apps_before: Vec::new(),
            apps_after: Vec::new(),
            taken_over: false,
        }
    }
}

pub const COLOR_BLACK: i64 = -16777216; // ARGB 0xFF000000

/// Wie eine Verbindung an Anmeldedaten bzw. Einstellungen kommt.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Inherit,
    Own,
    Group,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Additional {
    #[serde(default)]
    pub is_hyperv_host: bool,
    /// VM-Name, wenn die Verbindung eine Hyper-V-VM über den Host öffnet.
    #[serde(default)]
    pub hyperv_vm: String,
    /// Web: eigene Formularfelder dieser Seite über denen aus geerbten oder Gruppenanmeldedaten,
    /// damit eine Anmeldung für verschieden gebaute Seiten reicht. `None`: wie in den Anmeldedaten
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_form: Option<WebForm>,
}

/// Wie eine Webseite ausgefüllt wird: die Felder `web_*` aus `CredentialExtra`, ohne das, was zum Konto gehört.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WebForm {
    pub auto_submit: bool,
    pub auth_mode: u8,
    pub form_element: String,
    pub user_element: String,
    pub pass_element: String,
    pub otp_element: String,
    pub submit_element: String,
    pub fill_hosts: String,
    pub fill_delay_ms: u32,
}

impl WebForm {
    pub fn of(x: &CredentialExtra) -> Self {
        WebForm {
            auto_submit: x.web_auto_submit,
            auth_mode: x.web_auth_mode,
            form_element: x.web_form_element.clone(),
            user_element: x.web_user_element.clone(),
            pass_element: x.web_pass_element.clone(),
            otp_element: x.web_otp_element.clone(),
            submit_element: x.web_submit_element.clone(),
            fill_hosts: x.web_fill_hosts.clone(),
            fill_delay_ms: x.web_fill_delay_ms,
        }
    }

    /// Legt sich über die Formularfelder von `x`, Geheimnisse und OTP bleiben.
    pub fn apply(&self, x: &mut CredentialExtra) {
        let f = self.clone();
        x.web_auto_submit = f.auto_submit;
        x.web_auth_mode = f.auth_mode;
        x.web_form_element = f.form_element;
        x.web_user_element = f.user_element;
        x.web_pass_element = f.pass_element;
        x.web_otp_element = f.otp_element;
        x.web_submit_element = f.submit_element;
        x.web_fill_hosts = f.fill_hosts;
        x.web_fill_delay_ms = f.fill_delay_ms;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub target: String,
    pub sorting: i64,
    pub icon: String,
    pub color: i64,
    pub parent: String,
    /// Id der Einstellungen (eigene oder Gruppe), `None` = erben.
    pub setting: Option<String>,
    pub credential: Option<String>,
    pub protocol: Protocol,
    pub last_connection: Option<String>,
    pub last_con_time: i64,
    pub con_time: i64,
    pub additional: Additional,
    pub last_user: String,
    pub description: String,
    pub description_ex: String,
    pub extra: Vec<NameValue>,
    pub deleted: bool,
    pub jumplist: bool,
    pub mac: String,
    pub apps_before: Vec<i64>,
    pub apps_after: Vec<i64>,
}

impl Connection {
    pub fn new(parent: &str, protocol: Protocol) -> Self {
        Connection {
            id: new_id(),
            name: String::new(),
            target: String::new(),
            sorting: 0,
            icon: crate::icons::icon_for_protocol(protocol).to_string(),
            color: COLOR_BLACK,
            parent: parent.to_string(),
            setting: None,
            credential: None,
            protocol,
            last_connection: None,
            last_con_time: 0,
            con_time: 0,
            additional: Additional::default(),
            last_user: String::new(),
            description: String::new(),
            description_ex: String::new(),
            extra: Vec::new(),
            deleted: false,
            jumplist: false,
            mac: String::new(),
            apps_before: Vec::new(),
            apps_after: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Anmeldedaten

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CredentialExtra {
    #[serde(default)]
    pub save_password: bool,
    /// PuTTY: Name einer gespeicherten Schlüsseldatei oder Pfad zu .ppk / OpenSSH-Key.
    #[serde(default)]
    pub ssh_key: String,
    /// Web: Formular automatisch mit Enter absenden.
    #[serde(default)]
    pub web_auto_submit: bool,
    /// Web: 0 = Unbekannt, 1 = Standardauthentifizierung (HTTP), 2 = Formularbasiert
    #[serde(default)]
    pub web_auth_mode: u8,
    /// PuTTY: 0 = Pfad zur Datei, 1 = in der Datenbank abgelegt
    #[serde(default)]
    pub ssh_key_embedded: bool,
    /// PuTTY: eingebetteter Schlüssel (Base64) und Dateiendung
    #[serde(default)]
    pub ssh_key_data: String,
    #[serde(default)]
    pub ssh_key_ext: String,
    /// Web: ElementID (oder Name) des Anmeldeformulars; leer = ganze Seite. Gesetzt sucht das
    /// Einfüllen die Felder nur darin und schickt genau dieses Formular ab (RDM `FormId`)
    #[serde(default)]
    pub web_form_element: String,
    #[serde(default)]
    pub web_user_element: String,
    #[serde(default)]
    pub web_pass_element: String,
    /// Web: weitere Hosts (Komma getrennt), auf denen beim Laden eingefüllt wird, etwa die
    /// Anmeldeseite, auf die eine Seite weiterleitet (Sophos Central -> login.sophos.com)
    #[serde(default)]
    pub web_fill_hosts: String,
    /// Web: Wartezeit in ms nach dem Laden der Seite, bevor eingefüllt und abgeschickt wird
    /// (Seiten, die ihr Formular erst spät aufbauen); 0 = sofort
    #[serde(default)]
    pub web_fill_delay_ms: u32,
    /// Web: ElementID des Anmeldeknopfs; gesetzt klickt "Automatisch bestätigen" ihn statt Enter
    /// zu schicken (RDM `SubmitControlId`); leer oder `[Enter]` = wie bisher
    #[serde(default)]
    pub web_submit_element: String,
    /// Web: ElementID des OTP-Felds
    #[serde(default)]
    pub web_otp_element: String,
    /// Web: TOTP-Geheimnis (Base32 oder otpauth-Link). Im Speicher Klartext, in der Datenbank
    /// verschlüsselt wie das Kennwort (`db.rs save_credential`).
    #[serde(default)]
    pub otp_secret: String,
    /// Wohin der OTP-Code kommt (`otp::MODE_*`): eigenes Feld oder an Kennwort/Benutzername
    #[serde(default)]
    pub otp_mode: u8,
}

/// Platzhalter in den ElementID-Feldern: das Feld auf der Seite selbst suchen
pub const WEB_AUTO_USER: &str = "[UserName]";
pub const WEB_AUTO_PASS: &str = "[Password]";
pub const WEB_AUTO_OTP: &str = "[OTP]";

impl CredentialExtra {
    /// Leere ElementID-Felder einer Web-Anmeldung mit den Platzhaltern belegen.
    pub fn fill_web_defaults(&mut self) {
        for (f, d) in [(&mut self.web_user_element, WEB_AUTO_USER), (&mut self.web_pass_element, WEB_AUTO_PASS), (&mut self.web_otp_element, WEB_AUTO_OTP)] {
            if f.trim().is_empty() {
                *f = d.to_string();
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credential {
    pub id: String,
    pub name: String,
    pub username: String,
    /// Klartext im Speicher; in der Datenbank verschlüsselt.
    pub password: String,
    pub domain: String,
    pub is_group: bool,
    pub protocol: Protocol,
    pub extra: CredentialExtra,
    /// Ordner, in dessen Bereich die Zugangsdaten liegen. Steht in der Klartextspalte `scope`,
    /// nicht im versiegelten Inhalt.
    #[serde(default = "root_scope", skip_serializing)]
    pub scope: String,
}

impl Credential {
    pub fn new(protocol: Protocol, is_group: bool) -> Self {
        let id = new_id();
        let mut extra = CredentialExtra { save_password: true, ..Default::default() };
        if protocol == Protocol::Web {
            extra.fill_web_defaults();
        }
        Credential {
            name: if is_group { String::new() } else { id.to_lowercase() },
            id,
            username: String::new(),
            password: String::new(),
            domain: String::new(),
            is_group,
            protocol,
            extra,
            scope: root_scope(),
        }
    }
}

// ---------------------------------------------------------------------------
// Einstellungen je Protokoll

/// Eine Art, die diese Fassung nicht kennt (aus einer neueren), liest sich als `Tab`, statt die
/// ganze Einstellung unlesbar zu machen (`Deserialize` von Hand unten).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Default)]
pub enum RdpDisplay {
    #[default]
    Tab,
    Window,
    Fullscreen,
    /// Vollbild über mstsc.exe, ein Desktop über alle Monitore gespannt (`span monitors`)
    FullscreenAll,
    FullscreenNative,
    TabKeepResolution,
    /// Fenster über mstsc.exe statt über das Steuerelement (wie vor dem eigenen RDP-Fenster)
    WindowMstsc,
    /// Vollbild über mstsc.exe, jeder lokale Monitor ein eigener am Server (`use multimon`)
    FullscreenMulti,
}
impl RdpDisplay {
    pub const ALL: [RdpDisplay; 8] = [
        RdpDisplay::Tab,
        RdpDisplay::Window,
        RdpDisplay::WindowMstsc,
        RdpDisplay::Fullscreen,
        RdpDisplay::FullscreenMulti,
        RdpDisplay::FullscreenAll,
        RdpDisplay::FullscreenNative,
        RdpDisplay::TabKeepResolution,
    ];
    /// Name wie gespeichert (gleich dem Variantennamen, den `Serialize` schreibt)
    pub fn name(self) -> &'static str {
        match self {
            RdpDisplay::Tab => "Tab",
            RdpDisplay::Window => "Window",
            RdpDisplay::Fullscreen => "Fullscreen",
            RdpDisplay::FullscreenAll => "FullscreenAll",
            RdpDisplay::FullscreenNative => "FullscreenNative",
            RdpDisplay::TabKeepResolution => "TabKeepResolution",
            RdpDisplay::WindowMstsc => "WindowMstsc",
            RdpDisplay::FullscreenMulti => "FullscreenMulti",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            RdpDisplay::Tab => "rdp.disp.tab",
            RdpDisplay::Window => "rdp.disp.window",
            RdpDisplay::Fullscreen => "rdp.disp.full",
            RdpDisplay::FullscreenAll => "rdp.disp.fullall",
            RdpDisplay::FullscreenNative => "rdp.disp.fullnative",
            RdpDisplay::TabKeepResolution => "rdp.disp.tabres",
            RdpDisplay::WindowMstsc => "rdp.disp.windowmstsc",
            RdpDisplay::FullscreenMulti => "rdp.disp.fullmulti",
        }
    }
    pub fn embedded(self) -> bool {
        matches!(self, RdpDisplay::Tab | RdpDisplay::TabKeepResolution)
    }
}

impl<'de> Deserialize<'de> for RdpDisplay {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let name = String::deserialize(d)?;
        Ok(RdpDisplay::ALL.into_iter().find(|a| a.name() == name).unwrap_or(RdpDisplay::Tab))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum Where3 {
    #[default]
    Local,
    Remote,
    Third,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum GatewayMode {
    Auto,
    #[default]
    None,
    Specified,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RdpSettings {
    pub display: RdpDisplay,
    /// 8, 15, 16, 24, 32
    pub color_depth: u8,
    pub resolution: String,
    pub show_drag_contents: bool,
    pub bitmap_caching: bool,
    pub background: bool,
    pub themes: bool,
    pub smart_sizing: bool,
    pub menu_animations: bool,
    pub font_smoothing: bool,
    pub auto_detect_quality: bool,
    pub disable_compression: bool,
    /// Local = auf diesem Computer, Remote = auf dem Remotecomputer, Third = nicht wiedergeben
    pub sound: Where3,
    pub audio_capture: bool,
    /// Local = auf diesem Computer, Remote = auf dem Remotecomputer, Third = nur im Vollbildmodus
    pub keyboard_hook: Where3,
    pub all_drives: bool,
    pub drives: Vec<String>,
    pub console: bool,
    pub port: u16,
    pub clipboard: bool,
    pub smartcards: bool,
    pub printers: bool,
    pub disable_nla: bool,
    pub com_ports: bool,
    pub pnp_devices: bool,
    pub gateway: GatewayMode,
    pub gateway_server: String,
    pub gateway_bypass_local: bool,
    pub gateway_own_creds: bool,
    pub gateway_user: String,
    pub gateway_password: String,
    pub gateway_domain: String,
    /// RDS-Sammlung hinter einem Connection Broker (`loadbalanceinfo` der .rdp-Datei)
    #[serde(skip_serializing_if = "String::is_empty")]
    pub load_balance_info: String,
    pub start_program_enabled: bool,
    pub start_program: String,
    pub start_dir: String,
    /// 0 = verbinden ohne Warnung, 1 = keine Verbindung herstellen, 2 = Warnung anzeigen
    pub server_auth: u8,
    pub keyboard_layout: String,
    // Moderne Verfahren, die der aktuelle Windows-Client kann (mehrere Monitore sind eine Art,
    // `RdpDisplay::FullscreenMulti`; ein altes Feld `multimon` fällt beim Lesen weg)
    pub dynamic_resolution: bool,
    // Früher für alle RDP-Verbindungen gemeinsam (`RdpConfig`). `None` = nie gesetzt: es gilt,
    // was dort steht (`RdpSettings::apply_to`)
    /// Skalierung des Monitors an den Server weitergeben
    #[serde(skip_serializing_if = "Option::is_none")]
    pub high_dpi: Option<bool>,
    /// Nach einem Abbruch von selbst neu verbinden
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_reconnect: Option<bool>,
    /// Beim Trennen den Benutzer abmelden
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logoff_on_disconnect: Option<bool>,
    /// Abmelden über Tasten in der Sitzung statt über die WTS-Schnittstelle des Servers
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logoff_via_keyboard: Option<bool>,
    pub entra_auth: bool,
    pub restricted_admin: bool,
    pub remote_guard: bool,
    pub webauthn: bool,
    pub cameras: bool,
    pub usb_devices: bool,
    pub udp_transport: bool,
    pub remoteapp: bool,
    pub remoteapp_program: String,
    pub remoteapp_args: String,
}

impl Default for RdpSettings {
    fn default() -> Self {
        RdpSettings {
            display: RdpDisplay::Tab,
            color_depth: 32,
            resolution: "1400x1050".into(),
            show_drag_contents: true,
            bitmap_caching: true,
            background: true,
            themes: true,
            smart_sizing: true,
            menu_animations: true,
            font_smoothing: true,
            auto_detect_quality: false,
            disable_compression: true,
            sound: Where3::Third,
            audio_capture: false,
            keyboard_hook: Where3::Local,
            all_drives: false,
            drives: Vec::new(),
            console: false,
            port: 3389,
            clipboard: true,
            smartcards: false,
            printers: false,
            disable_nla: false,
            com_ports: false,
            pnp_devices: false,
            gateway: GatewayMode::None,
            gateway_server: String::new(),
            gateway_bypass_local: false,
            gateway_own_creds: false,
            gateway_user: String::new(),
            gateway_password: String::new(),
            gateway_domain: String::new(),
            load_balance_info: String::new(),
            start_program_enabled: false,
            start_program: String::new(),
            start_dir: String::new(),
            server_auth: 0,
            keyboard_layout: String::new(),
            dynamic_resolution: true,
            high_dpi: None,
            auto_reconnect: None,
            logoff_on_disconnect: None,
            logoff_via_keyboard: None,
            entra_auth: false,
            restricted_admin: false,
            remote_guard: false,
            webauthn: true,
            cameras: false,
            usb_devices: false,
            udp_transport: true,
            remoteapp: false,
            remoteapp_program: String::new(),
            remoteapp_args: String::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum PuttyProto {
    #[default]
    Ssh,
    Telnet,
    Rlogin,
    Raw,
}
impl PuttyProto {
    pub const ALL: [PuttyProto; 4] = [PuttyProto::Ssh, PuttyProto::Telnet, PuttyProto::Rlogin, PuttyProto::Raw];
    pub fn label(self) -> &'static str {
        match self {
            PuttyProto::Ssh => "SSH",
            PuttyProto::Telnet => "Telnet",
            PuttyProto::Rlogin => "Rlogin",
            PuttyProto::Raw => "RAW",
        }
    }
    pub fn switch(self) -> &'static str {
        match self {
            PuttyProto::Ssh => "-ssh",
            PuttyProto::Telnet => "-telnet",
            PuttyProto::Rlogin => "-rlogin",
            PuttyProto::Raw => "-raw",
        }
    }
    /// Wert für den Registry-Eintrag `Protocol` eines PuTTY-Profils.
    pub fn reg(self) -> &'static str {
        match self {
            PuttyProto::Ssh => "ssh",
            PuttyProto::Telnet => "telnet",
            PuttyProto::Rlogin => "rlogin",
            PuttyProto::Raw => "raw",
        }
    }
    pub fn default_port(self) -> u16 {
        match self {
            PuttyProto::Ssh => 22,
            PuttyProto::Telnet => 23,
            PuttyProto::Rlogin => 513,
            PuttyProto::Raw => 23,
        }
    }
}

/// PuTTY-Einstellungen, Tabs Allgemein/Logging/Aussehen/Erweitert.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PuttySettings {
    pub proto: PuttyProto,
    pub port: u16,
    /// 0 = Nur SSH Version 1, 1 = SSH Version 1, 2 = SSH Version 2 / Auto, 3 = Nur SSH Version 2
    pub ssh_version: u8,
    pub compression: bool,
    /// gespeichertes PuTTY-Profil; leer = "Nicht verwenden"
    pub profile: String,
    pub own_cmdline: bool,
    pub cmdline: String,
    // Logging
    /// 0 Deaktiviert, 1 Druckbare Ausgaben, 2 Alle Session Ausgaben, 3 SSH Packete, 4 SSH Packete & RAW Daten
    pub log_mode: u8,
    pub log_file: String,
    /// 0 Immer anhängen, 1 Immer überschreiben, 2 Vorher fragen
    pub log_exists: u8,
    pub log_omit_password: bool,
    pub log_omit_data: bool,
    pub log_flush: bool,
    // Aussehen
    pub font: String,
    pub font_size: u16,
    pub font_bold: bool,
    /// 0 Standard, 1 Mit Antialiasing, 2 Ohne Antialiasing, 3 ClearType
    pub font_quality: u8,
    pub hide_mouse: bool,
    pub cursor_blink: bool,
    /// 0 Block, 1 Unterstrich, 2 Vertikale Linie
    pub cursor_type: u8,
    // Erweitert: Terminal
    pub auto_wrap: bool,
    pub dec_origin: bool,
    pub cr_implies_lf: bool,
    pub lf_implies_cr: bool,
    pub bce: bool,
    pub blink_text: bool,
    pub answerback: String,
    /// 0 Force on, 1 Force off, 2 Auto
    pub local_echo: u8,
    pub local_edit: u8,
    pub printer: String,
    // Erweitert: Keyboard
    /// 0 Control-H, 1 Control-? (127)
    pub backspace: u8,
    /// 0 Standard, 1 rxvt
    pub home_end: u8,
    /// 0 ESC[n~, 1 Linux, 2 Xterm R6, 4 VT400, 5 VT100+, 6 SCO
    pub function_keys: u8,
    pub app_cursor_keys: u8,
    /// 0 Normal, 1 Application, 2 NetHack
    pub keypad: u8,
    pub altgr_compose: bool,
    pub ctrl_alt_differs: bool,
    // Erweitert: Colours
    pub ansi_colours: bool,
    pub xterm256: bool,
    pub bold_colour: bool,
    pub logical_palette: bool,
    pub system_colours: bool,
    pub colours: Vec<[u8; 3]>,
    // Windows-OpenSSH statt PuTTY, Weiterleitungen
    pub use_openssh: bool,
    pub x11_forward: bool,
    pub agent_forward: bool,
    pub keepalive: u32,
    pub local_forwards: String,
    /// Eingebautes Terminal statt PuTTY. Zusatzfeld: fehlt es, folgt die Wahl den Einstellungen
    /// (`uses_builtin`); ältere Clients lassen es beim Speichern weg.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin: Option<bool>,
    /// Mitschrift der Sitzung im Datenordner (nur eingebautes Terminal), standardmäßig aus.
    #[serde(default)]
    pub transcript: bool,
}

impl PuttySettings {
    /// Grund, warum nur PuTTY diese Einstellungen kann; `None`, wenn das eingebaute Terminal alles kann.
    pub fn putty_only(&self) -> Option<&'static str> {
        use crate::i18n::t;
        if self.own_cmdline { return Some(t("eigene Befehlszeile", "own command line")); }
        if !self.profile.is_empty() { return Some(t("gespeichertes PuTTY-Profil", "saved PuTTY profile")); }
        if self.proto != PuttyProto::Ssh { return Some(t("Telnet, Rlogin und RAW", "Telnet, Rlogin and RAW")); }
        if self.use_openssh { return Some(t("Windows-OpenSSH", "Windows OpenSSH")); }
        if !self.local_forwards.trim().is_empty() { return Some(t("Port-Weiterleitungen", "port forwardings")); }
        if self.x11_forward { return Some(t("X11-Weiterleitung", "X11 forwarding")); }
        if self.agent_forward { return Some(t("Agent-Weiterleitung", "agent forwarding")); }
        if self.log_mode != 0 { return Some(t("PuTTY-Logging", "PuTTY logging")); }
        if self.ssh_version == 0 { return Some(t("nur SSH 1", "SSH 1 only")); }
        None
    }

    /// Ausdrücklich gewählt, sonst das eingebaute Terminal, wenn es alles kann.
    pub fn uses_builtin(&self) -> bool {
        self.builtin.unwrap_or(self.putty_only().is_none())
    }
}

/// Die 22 Farben von PuTTY (Default Foreground ... ANSI White Bold), Standardwerte von PuTTY.
pub const PUTTY_COLOUR_NAMES: [&str; 22] = [
    "Default Foreground", "Default Bold Foreground", "Default Background", "Default Bold Background", "Cursor Text", "Cursor Colour",
    "ANSI Black", "ANSI Black Bold", "ANSI Red", "ANSI Red Bold", "ANSI Green", "ANSI Green Bold", "ANSI Yellow", "ANSI Yellow Bold",
    "ANSI Blue", "ANSI Blue Bold", "ANSI Magenta", "ANSI Magenta Bold", "ANSI Cyan", "ANSI Cyan Bold", "ANSI White", "ANSI White Bold",
];
pub const PUTTY_DEFAULT_COLOURS: [[u8; 3]; 22] = [
    [187, 187, 187], [255, 255, 255], [0, 0, 0], [85, 85, 85], [0, 0, 0], [0, 255, 0],
    [0, 0, 0], [85, 85, 85], [187, 0, 0], [255, 85, 85], [0, 187, 0], [85, 255, 85], [187, 187, 0], [255, 255, 85],
    [0, 0, 187], [85, 85, 255], [187, 0, 187], [255, 85, 255], [0, 187, 187], [85, 255, 255], [187, 187, 187], [255, 255, 255],
];

impl Default for PuttySettings {
    fn default() -> Self {
        PuttySettings {
            proto: PuttyProto::Ssh,
            port: 22,
            ssh_version: 2,
            compression: false,
            profile: String::new(),
            own_cmdline: false,
            cmdline: String::new(),
            log_mode: 0,
            log_file: String::new(),
            log_exists: 0,
            log_omit_password: true,
            log_omit_data: false,
            log_flush: true,
            font: "Courier New".into(),
            font_size: 10,
            font_bold: false,
            font_quality: 0,
            hide_mouse: false,
            cursor_blink: false,
            cursor_type: 0,
            auto_wrap: true,
            dec_origin: false,
            cr_implies_lf: false,
            lf_implies_cr: false,
            bce: true,
            blink_text: false,
            answerback: "PuTTY".into(),
            local_echo: 2,
            local_edit: 2,
            printer: String::new(),
            backspace: 0,
            home_end: 0,
            function_keys: 0,
            app_cursor_keys: 0,
            keypad: 0,
            altgr_compose: false,
            ctrl_alt_differs: true,
            ansi_colours: true,
            xterm256: true,
            bold_colour: true,
            logical_palette: false,
            system_colours: false,
            colours: PUTTY_DEFAULT_COLOURS.to_vec(),
            use_openssh: false,
            x11_forward: false,
            agent_forward: false,
            keepalive: 0,
            local_forwards: String::new(),
            builtin: None,
            transcript: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum VncApp {
    #[default]
    TightVnc,
    UltraVnc,
}

/// VNC-Einstellungen, dazu der eingebaute Viewer.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VncSettings {
    /// Eingebauter Viewer (`src/vnc`) statt `app`. Ein eigenes Feld und kein Wert von `VncApp`:
    /// ältere Programme verwürfen sonst die ganze Einstellung, so starten sie `app`. Fehlt es,
    /// stammt die Einstellung von einem solchen Programm: dann gilt `app` wie bisher.
    #[serde(default)]
    pub builtin: bool,
    pub app: VncApp,
    pub min_wait: u32,
    pub port: u16,
    pub disable_clipboard: bool,
    pub shared: bool,
    pub swap_mouse: bool,
    /// TightVNC: 256 Farben
    pub colors256: bool,
    pub view_only: bool,
    pub custom_quality: bool,
    pub quality: u8,
    pub custom_compression: bool,
    pub compression: u8,
    /// TightVNC: Raw 0, Hextile 5, Rre 6, Tight 7, Zrle 16
    pub tight_encoding: u8,
    /// UltraVNC: Raw 0, Rre 2, Corre 4, Hextile 5, Zlib 6, Tight 7, Zlibhex 8, Ultra 9, U2 10, Zrle 16, Zywrle 17
    pub ultra_encoding: u8,
    /// 0 Zeige Remote-Cursor, 1 Mauszeiger steuern können, 2 Remote-Cursor nicht anzeigen
    pub cursor_tracking: u8,
    /// 0 Unsichtbar, 1 Normal, 2 Pfeil, 3 Kleiner Punkt
    pub cursor_type: u8,
    /// UltraVNC Farbtiefe 0..6
    pub ultra_colors: u8,
    /// "An Fenstergröße anpassen"; eingebaut: Bild auf den Tab skalieren
    pub ultra_directx: bool,
    pub ultra_toolbar: bool,
    pub auto_scaling: bool,
    pub use_own_file: bool,
    pub own_file: String,
    /// Eingebaut: die Auflösung des Servers der Größe des Tabs anpassen (wenn er es kann)
    pub resize_server: bool,
    /// Eingebaut: Text an Server ohne erweiterte Zwischenablage als UTF-8 statt Latin-1 (Krfb)
    pub clipboard_utf8: bool,
    /// Eingebaut: über einen SSH-Tunnel (`ssh.exe -W`, `src/vnc/ssh.rs`)
    pub ssh_tunnel: bool,
    /// Leer: der Server der Verbindung selbst
    pub ssh_host: String,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub ssh_key_file: String,
    /// Kennwort am SSH-Server, mit Schlüsseldatei deren Passphrase. Anzeige nur über `secret_field`
    pub ssh_password: String,
}

/// Neu angelegte Einstellungen: eingebauter Viewer.
impl Default for VncSettings {
    fn default() -> Self {
        VncSettings {
            builtin: true,
            app: VncApp::TightVnc,
            min_wait: 2,
            port: 5900,
            disable_clipboard: true,
            shared: false,
            swap_mouse: false,
            colors256: false,
            view_only: false,
            custom_quality: false,
            quality: 5,
            custom_compression: false,
            compression: 5,
            tight_encoding: 7,
            ultra_encoding: 9,
            cursor_tracking: 0,
            cursor_type: 0,
            ultra_colors: 0,
            ultra_directx: true,
            ultra_toolbar: true,
            auto_scaling: false,
            use_own_file: false,
            own_file: String::new(),
            resize_server: false,
            clipboard_utf8: false,
            ssh_tunnel: false,
            ssh_host: String::new(),
            ssh_port: 22,
            ssh_user: String::new(),
            ssh_key_file: String::new(),
            ssh_password: String::new(),
        }
    }
}

/// Web-Einstellungen (WebSettings): Anzeige, Popup-Verhalten, Zertifikatsfehler. Die Wahl der
/// Es gibt nur WebView2, eine Angabe zur Engine überliest serde.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WebSettings {
    /// 0 Tab, 1 Fenster (Standardbrowser). 2 und 3 (Vollbild) laufen im Tab
    pub display: u8,
    /// 0 Normalmodus, 1 Blockieren, 2 Neues Fenster, 3 Neuer Tab
    pub popup: u8,
    pub ignore_cert_errors: bool,
    /// InPrivate: nichts wird gespeichert, Cookies und Cache enden mit dem Tab
    pub private_mode: bool,
    /// Beim Schließen Browser-Cache sowie Cookies und Seitendaten dieser Seite löschen
    pub clear_on_close: bool,
    /// Adressleiste über der Seite im Tab
    pub address_bar: bool,
}

impl Default for WebSettings {
    fn default() -> Self {
        WebSettings { display: 0, popup: 0, ignore_cert_errors: false, private_mode: false, clear_on_close: false, address_bar: false }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ExtAppSettings {
    pub program: String,
    pub workdir: String,
    pub params: String,
    pub integrate: bool,
    pub min_wait: u32,
    pub max_wait: u32,
}

impl Default for ExtAppSettings {
    fn default() -> Self {
        ExtAppSettings { program: String::new(), workdir: String::new(), params: String::new(), integrate: false, min_wait: 0, max_wait: 10 }
    }
}

/// Protokoll eines Dateitransfers
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferProto {
    #[default]
    Sftp,
    /// FTP mit TLS auf dem normalen Port (AUTH TLS)
    Ftpes,
    /// FTP, von Anfang an über TLS
    Ftps,
    Ftp,
    WebDavs,
    WebDav,
}

impl TransferProto {
    pub const ALL: [TransferProto; 6] = [TransferProto::Sftp, TransferProto::Ftpes, TransferProto::Ftps, TransferProto::Ftp, TransferProto::WebDavs, TransferProto::WebDav];

    pub fn label(self) -> &'static str {
        match self {
            TransferProto::Sftp => "SFTP (SSH)",
            TransferProto::Ftpes => "FTP mit TLS (AUTH TLS)",
            TransferProto::Ftps => "FTPS (implizites TLS)",
            TransferProto::Ftp => "FTP",
            TransferProto::WebDavs => "WebDAV (HTTPS)",
            TransferProto::WebDav => "WebDAV (HTTP)",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            TransferProto::Sftp => 22,
            TransferProto::Ftpes | TransferProto::Ftp => 21,
            TransferProto::Ftps => 990,
            TransferProto::WebDavs => 443,
            TransferProto::WebDav => 80,
        }
    }

    /// Verbindungsart, zu der es gehört
    pub fn protocol(self) -> Protocol {
        match self {
            TransferProto::Sftp => Protocol::Sftp,
            TransferProto::Ftpes | TransferProto::Ftps | TransferProto::Ftp => Protocol::Ftp,
            TransferProto::WebDavs | TransferProto::WebDav => Protocol::WebDav,
        }
    }

    pub fn is_ftp(self) -> bool {
        matches!(self, TransferProto::Ftpes | TransferProto::Ftps | TransferProto::Ftp)
    }

    pub fn is_dav(self) -> bool {
        matches!(self, TransferProto::WebDavs | TransferProto::WebDav)
    }

    /// Kennwort und Daten gehen lesbar durchs Netz
    pub fn in_the_clear(self) -> bool {
        matches!(self, TransferProto::Ftp | TransferProto::WebDav)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TransferSettings {
    pub proto: TransferProto,
    pub port: u16,
    /// Ohne Benutzer und Kennwort anmelden (FTP: "anonymous")
    pub anonymous: bool,
    /// Ordner auf dem Server beim Verbinden, leer = der des Servers
    pub remote_dir: String,
    /// Ordner auf diesem PC beim Verbinden, leer = der zuletzt benutzte
    pub local_dir: String,
    /// FTP: aktiver Modus
    pub active: bool,
    /// FTP: Zeichensatz der Namen, Reihenfolge wie `transfer_core::charset::Charset::from_index`
    pub charset: u8,
    /// WebDAV: Pfad der Wurzel, etwa /remote.php/dav/files/name/
    pub dav_root: String,
    /// SFTP: Kompression
    pub compression: bool,
    /// Verbindung offen halten, Sekunden, 0 = aus
    pub keepalive: u32,
    /// Höchstens KB/s, 0 = ohne Grenze
    pub limit_down: u32,
    pub limit_up: u32,
}

impl Default for TransferSettings {
    fn default() -> Self {
        TransferSettings {
            proto: TransferProto::Sftp,
            port: 22,
            anonymous: false,
            remote_dir: String::new(),
            local_dir: String::new(),
            active: false,
            charset: 0,
            dav_root: "/".into(),
            compression: false,
            keepalive: 60,
            limit_down: 0,
            limit_up: 0,
        }
    }
}

impl TransferSettings {
    /// Vorgaben für dieses Protokoll, mit seinem Port
    pub fn of(p: TransferProto) -> Self {
        TransferSettings { proto: p, port: p.default_port(), ..Default::default() }
    }

    /// Anderes Protokoll wählen: ein Port, der noch der übliche war, zieht mit.
    pub fn set_proto(&mut self, p: TransferProto) {
        if self.port == 0 || self.port == self.proto.default_port() {
            self.port = p.default_port();
        }
        self.proto = p;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum ProtoSettings {
    Rdp(RdpSettings),
    Putty(PuttySettings),
    Vnc(VncSettings),
    Web(WebSettings),
    ExtApp(ExtAppSettings),
    Transfer(TransferSettings),
}

impl ProtoSettings {
    pub fn default_for(p: Protocol) -> Self {
        match p {
            Protocol::Rdp => ProtoSettings::Rdp(RdpSettings::default()),
            Protocol::Putty => ProtoSettings::Putty(PuttySettings::default()),
            Protocol::Vnc => ProtoSettings::Vnc(VncSettings::default()),
            Protocol::Web => ProtoSettings::Web(WebSettings::default()),
            Protocol::ExtApp => ProtoSettings::ExtApp(ExtAppSettings::default()),
            Protocol::Sftp => ProtoSettings::Transfer(TransferSettings::default()),
            Protocol::Ftp => ProtoSettings::Transfer(TransferSettings::of(TransferProto::Ftpes)),
            Protocol::WebDav => ProtoSettings::Transfer(TransferSettings::of(TransferProto::WebDavs)),
        }
    }
    pub fn protocol(&self) -> Protocol {
        match self {
            ProtoSettings::Rdp(_) => Protocol::Rdp,
            ProtoSettings::Putty(_) => Protocol::Putty,
            ProtoSettings::Vnc(_) => Protocol::Vnc,
            ProtoSettings::Web(_) => Protocol::Web,
            ProtoSettings::ExtApp(_) => Protocol::ExtApp,
            ProtoSettings::Transfer(s) => s.proto.protocol(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SettingProfile {
    pub id: String,
    pub name: String,
    pub is_group: bool,
    pub protocol: Protocol,
    pub data: ProtoSettings,
    /// Ordner, in dessen Bereich die Einstellungen liegen. Steht in der Klartextspalte `scope`,
    /// nicht im versiegelten Inhalt.
    #[serde(default = "root_scope", skip_serializing)]
    pub scope: String,
}

impl SettingProfile {
    pub fn new(protocol: Protocol, is_group: bool) -> Self {
        let id = new_id();
        SettingProfile {
            name: if is_group { String::new() } else { id.to_lowercase() },
            id,
            is_group,
            protocol,
            data: ProtoSettings::default_for(protocol),
            scope: root_scope(),
        }
    }
}

// ---------------------------------------------------------------------------
// Protokollweite Konfiguration

/// Gemeinsam für alle RDP-Verbindungen. Einstellbar ist davon nur noch Hyper-V (Optionen >
/// Programme); die vier ersten Werte stehen jetzt in der Verbindung und gelten hier nur noch für
/// Einstellungen, in denen sie nie gesetzt wurden.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RdpConfig {
    pub logoff_on_disconnect: bool,
    pub logoff_via_keyboard: bool,
    pub auto_reconnect: bool,
    pub high_dpi: bool,
    pub hyperv_auto_refresh: bool,
    pub hyperv_refresh_secs: u32,
    pub hyperv_host_resources: bool,
    pub hyperv_resources_secs: u32,
}
impl RdpSettings {
    /// Lastausgleich, wie er hinausgeht: eine Zeile ohne Rand. Ein Umbruch darin hinge der
    /// .rdp-Datei weitere Einstellungen an.
    pub fn load_balance(&self) -> String {
        self.load_balance_info.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string()
    }

    /// Was in der Verbindung gesetzt ist, geht vor den alten gemeinsamen Werten.
    pub fn apply_to(&self, c: &mut RdpConfig) {
        for (own, v) in [
            (self.high_dpi, &mut c.high_dpi),
            (self.auto_reconnect, &mut c.auto_reconnect),
            (self.logoff_on_disconnect, &mut c.logoff_on_disconnect),
            (self.logoff_via_keyboard, &mut c.logoff_via_keyboard),
        ] {
            if let Some(on) = own {
                *v = on;
            }
        }
    }
}

impl Default for RdpConfig {
    fn default() -> Self {
        RdpConfig {
            logoff_on_disconnect: false,
            logoff_via_keyboard: false,
            auto_reconnect: true,
            high_dpi: false,
            hyperv_auto_refresh: false,
            hyperv_refresh_secs: 30,
            hyperv_host_resources: true,
            hyperv_resources_secs: 10,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VncConfig {
    pub tightvnc_path: String,
    pub ultravnc_path: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PuttyConfig {
    pub putty_path: String,
}

// ---------------------------------------------------------------------------
// Externe Anwendungen, Tastenfolgen, Log

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtApp {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub args: String,
    /// "Als Administrator starten" (Spalte UseCreds)
    pub run_as_admin: bool,
    pub working_dir: String,
    pub integrate: bool,
    pub min_wait: i64,
    pub max_wait: i64,
    pub wait_for_exit: bool,
    pub max_exit_wait: i64,
    pub show_in_context: bool,
}

impl Default for ExtApp {
    fn default() -> Self {
        ExtApp {
            id: 0,
            name: String::new(),
            path: String::new(),
            args: String::new(),
            run_as_admin: false,
            working_dir: String::new(),
            integrate: false,
            min_wait: 0,
            max_wait: 10,
            wait_for_exit: false,
            max_exit_wait: 10,
            show_in_context: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeySequence {
    pub id: String,
    pub name: String,
    pub description: String,
    pub sequence: String,
    /// Nur für diesen Verbindungstyp anzeigen; `None` = überall.
    pub protocol: Option<Protocol>,
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub id: i64,
    pub class: String,
    pub message: String,
    pub target: String,
    pub date: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IconRow {
    pub id: String,
    /// In der Datenbankdatei als Base64-Text, nicht als Zahlenliste
    #[serde(with = "png_base64")]
    pub png: Vec<u8>,
    pub system: bool,
    pub name: String,
}

/// Serde für `IconRow::png`: Bytes als Base64-Text.
mod png_base64 {
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(b))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(text).map_err(serde::de::Error::custom)
    }
}

/// Plugins, die die App mitbringt; die Tabelle `Plugins` merkt sich die aktivierten.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Plugin {
    AdImport,
    ExternalLink,
    Msra,
    PortScanner,
    RdpImport,
    RdmImport,
}

impl Plugin {
    pub const ALL: [Plugin; 6] = [Plugin::AdImport, Plugin::ExternalLink, Plugin::Msra, Plugin::PortScanner, Plugin::RdpImport, Plugin::RdmImport];
    pub fn file(self) -> &'static str {
        match self {
            Plugin::AdImport => "AdImport",
            Plugin::ExternalLink => "ExternalLink",
            Plugin::Msra => "Msra",
            Plugin::PortScanner => "PortScanner",
            Plugin::RdpImport => "RdpImport",
            Plugin::RdmImport => "RdmImport",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Plugin::AdImport => "plugin.adimport",
            Plugin::ExternalLink => "plugin.extlink",
            Plugin::Msra => "plugin.msra",
            Plugin::PortScanner => "plugin.portscan",
            Plugin::RdpImport => "plugin.rdpimport",
            Plugin::RdmImport => "plugin.rdmimport",
        }
    }
    pub fn desc_key(self) -> &'static str {
        match self {
            Plugin::AdImport => "plugin.adimport.desc",
            Plugin::ExternalLink => "plugin.extlink",
            Plugin::Msra => "plugin.msra",
            Plugin::PortScanner => "plugin.portscan",
            Plugin::RdpImport => "plugin.rdpimport.desc",
            Plugin::RdmImport => "plugin.rdmimport.desc",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SFTP liest und schreibt den Namen, den die gemeinsame Art bis 1.6.5 hatte; jede Art beginnt mit
    /// Einstellungen, die zu ihr gehören.
    #[test]
    fn transfer_kinds() {
        assert_eq!(serde_json::to_string(&Protocol::Sftp).unwrap(), "\"Transfer\"");
        assert_eq!(serde_json::from_str::<Protocol>("\"Transfer\"").unwrap(), Protocol::Sftp);
        for p in Protocol::ALL {
            assert_eq!(ProtoSettings::default_for(p).protocol(), p);
            assert_eq!(Protocol::from_guid(p.guid()), Some(p));
            assert_eq!(serde_json::from_str::<Protocol>(&serde_json::to_string(&p).unwrap()).unwrap(), p);
        }
        let port = |p| match ProtoSettings::default_for(p) {
            ProtoSettings::Transfer(s) => s.port,
            _ => 0,
        };
        assert_eq!([Protocol::Sftp, Protocol::Ftp, Protocol::WebDav].map(port), [22, 21, 443]);
        for p in TransferProto::ALL {
            assert!(p.protocol().is_transfer() && p.is_ftp() == (p.protocol() == Protocol::Ftp) && p.is_dav() == (p.protocol() == Protocol::WebDav));
        }
    }

    /// Gespeicherte Einstellungen ohne das Feld stammen von einem Programm ohne eingebauten
    /// Viewer: sie behalten ihren Viewer. Neu angelegte nehmen den eingebauten.
    #[test]
    fn vnc_builtin_only_for_new_settings() {
        let old: ProtoSettings = serde_json::from_str(r#"{"Vnc":{"app":"UltraVnc","port":5901,"view_only":true}}"#).unwrap();
        let ProtoSettings::Vnc(v) = old else { panic!("VNC erwartet") };
        assert!(!v.builtin && !v.resize_server);
        assert_eq!((v.app, v.port, v.view_only), (VncApp::UltraVnc, 5901, true));
        let empty: VncSettings = serde_json::from_str("{}").unwrap();
        assert!(!empty.builtin, "auch ganz leer wie bisher");

        assert!(VncSettings::default().builtin);
        let json = serde_json::to_string(&VncSettings { resize_server: true, ..Default::default() }).unwrap();
        let back: VncSettings = serde_json::from_str(&json).unwrap();
        assert!(back.builtin && back.resize_server);
    }

    /// Einstellungen ohne die Felder des SSH-Tunnels verbinden weiter direkt, Port 22 ist vorbelegt.
    #[test]
    fn vnc_without_tunnel_fields_connects_directly() {
        let ProtoSettings::Vnc(v) = serde_json::from_str(r#"{"Vnc":{"builtin":true,"port":5900}}"#).unwrap() else { panic!("VNC erwartet") };
        assert!(v.builtin && !v.ssh_tunnel);
        assert_eq!((v.ssh_port, v.ssh_host.as_str(), v.ssh_password.as_str()), (22, "", ""));
        let full = VncSettings { ssh_tunnel: true, ssh_host: "sprung".into(), ssh_port: 2222, ssh_user: "tester".into(), ssh_key_file: "~/.ssh/id_test".into(), ssh_password: "geheim".into(), ..Default::default() };
        assert_eq!(serde_json::from_str::<VncSettings>(&serde_json::to_string(&full).unwrap()).unwrap(), full);
    }

    /// Ein Programm bis 1.1.3 kennt die neuen Felder nicht: es liest die Einstellung trotzdem und
    /// startet TightVNC.
    #[test]
    fn older_client_reads_new_vnc_settings() {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct OldVnc {
            app: VncApp,
            port: u16,
            own_file: String,
        }
        #[derive(Deserialize)]
        enum OldSettings {
            Vnc(OldVnc),
        }
        let json = serde_json::to_string(&ProtoSettings::Vnc(VncSettings { port: 5907, own_file: "x".into(), ..Default::default() })).unwrap();
        let OldSettings::Vnc(v) = serde_json::from_str(&json).expect("lesbar");
        assert_eq!((v.app, v.port, v.own_file.as_str()), (VncApp::TightVnc, 5907, "x"));
    }

    /// Fehlt `builtin`, folgt die Wahl den Einstellungen: was nur PuTTY kann, startet PuTTY.
    #[test]
    fn putty_builtin_follows_settings_when_missing() {
        let p = |j: &str| match serde_json::from_str::<ProtoSettings>(j).unwrap() { ProtoSettings::Putty(p) => p, o => panic!("{o:?}") };
        assert!(p(r#"{"Putty":{"port":22}}"#).uses_builtin(), "schlicht: eingebaut");
        for j in [r#"{"Putty":{"own_cmdline":true}}"#, r#"{"Putty":{"profile":"x"}}"#, r#"{"Putty":{"proto":"Telnet"}}"#,
                  r#"{"Putty":{"use_openssh":true}}"#, r#"{"Putty":{"local_forwards":"8080:x:80"}}"#, r#"{"Putty":{"x11_forward":true}}"#,
                  r#"{"Putty":{"agent_forward":true}}"#, r#"{"Putty":{"log_mode":1}}"#, r#"{"Putty":{"ssh_version":0}}"#] {
            let s = p(j);
            assert!(!s.uses_builtin() && s.putty_only().is_some(), "{j}");
        }
        assert!(p(r#"{"Putty":{"own_cmdline":true,"builtin":true}}"#).uses_builtin(), "ausgewählt ist ausgewählt");
        assert!(!p(r#"{"Putty":{"builtin":false}}"#).uses_builtin());
        assert!(!PuttySettings::default().transcript && PuttySettings::default().uses_builtin());
        // Ältere Clients: das Feld fehlt nach dem Speichern, nichts sonst geht verloren
        let s = PuttySettings { builtin: Some(false), transcript: true, ..Default::default() };
        let json = serde_json::to_string(&ProtoSettings::Putty(s.clone())).unwrap();
        assert!(json.contains("\"builtin\":false") && json.contains("\"transcript\":true"));
    }
}
