//! RDP im Tab über das ActiveX-Steuerelement des Remotedesktop-Clients (`mstscax.dll`). Ohne mstsc.exe und ohne .rdp-Datei:
//! - keine Warnung "Unbekannte Remoteverbindung", die Windows seit April 2026 bei jeder nicht
//!   signierten .rdp-Datei zeigt (und die dabei alle Umleitungen abschaltet)
//! - das Kennwort geht direkt ans Steuerelement (`ClearTextPassword`). Es ist keine gespeicherte
//!   Anmeldung in der Windows-Anmeldeverwaltung, Credential Guard lässt es deshalb zu.
//!
//! Gehostet über `AtlAxWin` aus der `atl.dll` von Windows, angesprochen per IDispatch (späte
//! Bindung über Namen). Die Schnittstellen ohne IDispatch (`IMsRdpClientNonScriptable3/5`,
//! `IMsRdpExtendedSettings`, Laufwerke) gehen über ihre Vtable; Plätze, IIDs und DISPIDs stammen
//! aus der Typbibliothek von mstscax.dll 10.0.26100.
//!
//! Gezeigt wird im Tab, im eigenen Fenster (`rdp_window`, Modus "Fenster" oder aus dem Tab gelöst,
//! das Steuerelement wird dafür umgehängt, `reparent`) und im Vollbild. Die Arten über mehrere
//! Monitore, RemoteApp und USB-/Kamera-Umleitung laufen weiter über mstsc.exe (`uses_activex`).

use crate::i18n::{t, tf};
use crate::model::{GatewayMode, ProtoSettings, RdpDisplay, RdpSettings, Where3};
use crate::session::LaunchSpec;
use crate::winutil::Hwnd;
use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::core::{implement, interface, IUnknown, Interface, BSTR, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{E_NOTIMPL, VARIANT_BOOL};
use windows::Win32::System::Com::{IConnectionPointContainer, IDispatch, IDispatch_Impl, IDispatch_Vtbl, ITypeInfo, DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS, EXCEPINFO};
use windows::Win32::System::Ole::{OleInitialize, DISPID_PROPERTYPUT};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_BOOL, VT_BSTR, VT_DISPATCH, VT_I2, VT_I4, VT_UI4};

/// Steuerelemente vom neuesten abwärts (Klassen "MsRdpClientNNotSafeForScripting").
const CLSIDS: &[(u32, GUID)] = &[
    (12, GUID::from_u128(0x3F859AA3_C2D4_4FAA_B0E4_FD0C9C4E5E3A)),
    (11, GUID::from_u128(0x1DF7C823_B2D4_4B54_975A_F2AC5D7CF8B8)),
    (10, GUID::from_u128(0xA0C63C30_F08D_4AB4_907C_34905D770C7D)),
    (9, GUID::from_u128(0x8B918B82_7985_4C24_89DF_C33AD2BBFBCD)),
    (8, GUID::from_u128(0xA3BC03A0_041D_42E3_AD22_882B7865C9C5)),
];

/// Duale Schnittstellen des Steuerelements vom neuesten abwärts. Die allgemeine IDispatch des
/// Steuerelements kennt die Eigenschaften nicht (GetIDsOfNames("Server") = DISP_E_UNKNOWNNAME).
const IID_CLIENTS: &[GUID] = &[
    GUID::from_u128(0x7ED92C39_EB38_4927_A70A_708AC5A59321), // IMsRdpClient10
    GUID::from_u128(0x28904001_04B6_436C_A55B_0AF1A0883DC9), // IMsRdpClient9
    GUID::from_u128(0x4247E044_9271_43A9_BC49_E2AD9E855D62), // IMsRdpClient8
    GUID::from_u128(0xB2A5B5CE_3461_444A_91D4_ADD26D070638), // IMsRdpClient7
];
const IID_NONSCRIPTABLE: GUID = GUID::from_u128(0x2F079C4C_87B2_4AFD_97AB_20CDB43038AE);
const IID_NONSCRIPTABLE3: GUID = GUID::from_u128(0xB3378D90_0728_45C7_8ED7_B6159FB92219);
const IID_NONSCRIPTABLE5: GUID = GUID::from_u128(0x4F6996D5_D7B1_412C_B0FF_063718566907);
const IID_EXTENDED: GUID = GUID::from_u128(0x302D8188_0052_4807_806A_362B628F9AC5);

// Vtable-Plätze (Typbibliothek, oVft / 8)
const SLOT_CLEARTEXT_PASSWORD: usize = 3;
const SLOT_PROMPT_FOR_CREDENTIALS: usize = 19;
const SLOT_ENABLE_CREDSSP: usize = 23;
const SLOT_DRIVE_COLLECTION: usize = 30;
const SLOT_ALLOW_PROMPTING: usize = 63;
/// IMsRdpClientNonScriptable::SendKeys (oVft 112)
const SLOT_SEND_KEYS: usize = 14;
const SLOT_EXT_PUT_PROPERTY: usize = 3;
const SLOT_DRIVES_RESCAN: usize = 3;
const SLOT_DRIVES_BY_INDEX: usize = 4;
const SLOT_DRIVES_COUNT: usize = 5;
const SLOT_DRIVE_NAME: usize = 3;
const SLOT_DRIVE_PUT_STATE: usize = 4;

/// Ereignisse des Steuerelements (IMsTscAxEvents).
#[interface("336D5562-EFA8-482E-8CB3-C5C0FC7A7DB6")]
unsafe trait IMsTscAxEvents: IDispatch {}

const EV_CONNECTED: i32 = 2;
const EV_LOGIN_COMPLETE: i32 = 3;
const EV_DISCONNECTED: i32 = 4;
const EV_REQUEST_GO_FULLSCREEN: i32 = 8;
const EV_REQUEST_LEAVE_FULLSCREEN: i32 = 9;
const EV_FATAL_ERROR: i32 = 10;
const EV_DESKTOP_SIZE: i32 = 12;
const EV_REQUEST_MINIMIZE: i32 = 14;

/// Schalter, wann eine RDP-Verbindung über das Steuerelement läuft.
pub fn uses_activex(s: &RdpSettings) -> bool {
    matches!(s.display, RdpDisplay::Tab | RdpDisplay::TabKeepResolution | RdpDisplay::Window | RdpDisplay::Fullscreen)
        && !s.remoteapp
        && !s.usb_devices
        && !s.cameras
}

/// Flächen `cut` (Koordinaten des Hauptfensters) über dem Steuerelement an `r`, relativ zu diesem
/// und auf es beschnitten; was daneben liegt, fällt weg.
pub fn holes_in(r: (i32, i32, i32, i32), cut: &[(i32, i32, i32, i32)]) -> Vec<(i32, i32, i32, i32)> {
    cut.iter()
        .filter_map(|&(x, y, w, h)| {
            let (l, t) = (x.max(r.0), y.max(r.1));
            let (rr, b) = ((x + w).min(r.0 + r.2), (y + h).min(r.1 + r.3));
            (rr > l && b > t).then(|| (l - r.0, t - r.1, rr - l, b - t))
        })
        .collect()
}

/// Dynamische Auflösung gilt im Tab und im eigenen Fenster (auch gelöst und zurückgeholt), nicht
/// bei fester Auflösung im Tab und nicht im Vollbild.
fn dynamic_resolution(s: &RdpSettings) -> bool {
    s.dynamic_resolution && matches!(s.display, RdpDisplay::Tab | RdpDisplay::Window)
}

/// Folgt die Gegenstelle der Fläche, in der das Steuerelement gerade hängt? Mit dynamischer
/// Auflösung, und bei Art "Vollbild" immer (unabhängig vom Haken): im Vollbild der Monitor, nach
/// "Wiederherstellen" der Tab, gelöst das Fenster.
fn follows_size(s: &RdpSettings) -> bool {
    dynamic_resolution(s) || s.display == RdpDisplay::Fullscreen
}

/// Ob die dynamische Auflösung bei diesen Einstellungen wirkt und damit "Auflösung anpassen"
/// aussticht, je nachdem ob das Steuerelement oder mstsc.exe die Verbindung führt.
pub fn dynamic_wins(s: &RdpSettings) -> bool {
    if uses_activex(s) { dynamic_resolution(s) } else { crate::proto_rdp::mstsc_dynamic(s) }
}

/// Ob die dynamische Auflösung bei Art und Weg dieser Einstellungen wirken kann, unabhängig vom
/// Haken selbst (Dialog graut ihn sonst aus).
pub fn dynamic_possible(s: &RdpSettings) -> bool {
    let mut s = s.clone();
    s.dynamic_resolution = true;
    dynamic_wins(&s)
}

/// Größe der Gegenstelle beim Verbinden: im Tab die Tabfläche `win`; im eigenen Fenster die
/// eingetragene Auflösung, ohne gültige die Innenfläche `win`; im Vollbild ebenfalls die
/// Innenfläche, denn das Sitzungsfenster liegt dann schon randlos über dem Monitor; Tab mit fester
/// Auflösung die eingetragene, ohne gültige 800x600.
pub fn desktop_size(s: &RdpSettings, win: (i32, i32)) -> (i32, i32) {
    match s.display {
        RdpDisplay::Tab | RdpDisplay::Fullscreen => win,
        RdpDisplay::Window => crate::proto_rdp::parse_resolution(&s.resolution).filter(|r| r.0 > 0 && r.1 > 0).unwrap_or(win),
        _ => crate::proto_rdp::parse_resolution(&s.resolution).unwrap_or((800, 600)),
    }
}

/// Anzeige der Gegenstelle: Größe in Pixeln und Skalierung (Desktop- und Gerätefaktor).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Desk {
    pub size: (i32, i32),
    pub scale: (u32, u32),
}

/// Skalierung für die Gegenstelle: mit "Hohe DPI an den Server weitergeben" die des Monitors, sonst 100 %.
fn session_scale(high_dpi: bool, dpi: u32) -> (u32, u32) {
    if high_dpi { crate::proto_rdp::scale_factors(dpi) } else { (100, 100) }
}

/// Muss die Gegenstelle neu eingerichtet werden, wenn das Vollbild auf einem Monitor `monitor`
/// beginnt und sie gerade `desk` hat? Nur bei Art "Vollbild": Tab und Fenster mit dynamischer
/// Auflösung folgen der Fenstergröße ohnehin (`place`), feste Auflösungen bleiben.
fn fullscreen_resize(s: &RdpSettings, desk: Desk, monitor: Desk) -> bool {
    s.display == RdpDisplay::Fullscreen && desk != monitor && monitor.size.0 > 0 && monitor.size.1 > 0
}

/// So lange nach dem Verbinden wartet `poll` auf die Anmeldung. xrdp meldet sie nie: danach gilt die
/// Sitzung auch so als verbunden.
const LOGIN_WAIT: Duration = Duration::from_secs(15);

/// Trenngründe (`OnDisconnected`), die an Konto oder Kennwort liegen: falsch, unbekannt, deaktiviert,
/// eingeschränkt, gesperrt, abgelaufen, Kennwort abgelaufen, Kennwort muss geändert werden.
fn login_refused(reason: i32) -> bool {
    matches!(reason, 2055 | 2567 | 2823 | 3079 | 3335 | 3591 | 3847 | 4615)
}

#[derive(Default)]
struct Events {
    /// Server erreicht; die Anmeldung kann noch ausstehen (Anmeldemaske ohne NLA)
    reached: Option<Instant>,
    logged_in: bool,
    disconnected: Option<i32>,
    fatal: Option<i32>,
    minimize: bool,
    /// `OnRequestGoFullScreen` / `OnRequestLeaveFullScreen` (Strg+Alt+Pause und eigenes Setzen von
    /// `FullScreen`): das Sitzungsfenster stellt das Vollbild (`ContainerHandledFullScreen`)
    fullscreen_request: Option<bool>,
    /// Auflösung der Sitzung am Server: erst die angeforderte, dann was das Steuerelement meldet
    /// (`OnRemoteDesktopSizeChange`)
    desktop: Option<(i32, i32)>,
}

#[implement(IMsTscAxEvents)]
struct Sink {
    ev: Rc<RefCell<Events>>,
}

impl IMsTscAxEvents_Impl for Sink_Impl {}

impl IDispatch_Impl for Sink_Impl {
    fn GetTypeInfoCount(&self) -> windows::core::Result<u32> {
        Ok(0)
    }
    fn GetTypeInfo(&self, _i: u32, _l: u32) -> windows::core::Result<ITypeInfo> {
        Err(E_NOTIMPL.into())
    }
    fn GetIDsOfNames(&self, _r: *const GUID, _n: *const PCWSTR, _c: u32, _l: u32, _d: *mut i32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Invoke(&self, id: i32, _r: *const GUID, _l: u32, _f: DISPATCH_FLAGS, params: *const DISPPARAMS, _res: *mut VARIANT, _e: *mut EXCEPINFO, _a: *mut u32) -> windows::core::Result<()> {
        // Argumente stehen rückwärts
        let arg = |i: u32| unsafe { params.as_ref().filter(|p| p.cArgs > i).and_then(|p| var_i32(&*p.rgvarg.add((p.cArgs - 1 - i) as usize))) };
        let first = || arg(0);
        let Ok(mut ev) = self.ev.try_borrow_mut() else { return Ok(()) };
        match id {
            EV_CONNECTED => {
                debug("verbunden, Anmeldung steht noch aus");
                ev.reached = Some(Instant::now());
                if let Some(ctx) = crate::web::WAKE.get() {
                    ctx.request_repaint_after(LOGIN_WAIT);
                }
            }
            EV_LOGIN_COMPLETE => ev.logged_in = true,
            EV_DISCONNECTED => ev.disconnected = Some(first().unwrap_or(-1)),
            EV_REQUEST_GO_FULLSCREEN => ev.fullscreen_request = Some(true),
            EV_REQUEST_LEAVE_FULLSCREEN => ev.fullscreen_request = Some(false),
            EV_FATAL_ERROR => ev.fatal = Some(first().unwrap_or(0)),
            EV_REQUEST_MINIMIZE => ev.minimize = true,
            EV_DESKTOP_SIZE => {
                if let (Some(w), Some(h)) = (arg(0), arg(1)) {
                    debug(&format!("Auflösung der Sitzung: {w}x{h}"));
                    ev.desktop = Some((w, h));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Was `poll` meldet.
pub enum AxState {
    Connecting,
    /// Gerade verbunden (einmal)
    Connected,
    Running,
    /// Beendet; `Some(text)` bei einem Fehler
    Closed(Option<String>),
}

pub struct RdpAx {
    spec: LaunchSpec,
    hwnd: Hwnd,
    disp: Option<IDispatch>,
    unk: Option<IUnknown>,
    ev: Rc<RefCell<Events>>,
    advise: Option<(windows::Win32::System::Com::IConnectionPoint, u32)>,
    reported_connected: bool,
    last: Option<(i32, i32, i32, i32, bool)>,
    /// Ausgeschnittene Flächen (`set_holes`), relativ zum Steuerelement
    holes: Vec<(i32, i32, i32, i32)>,
    /// Nimmt Eingaben an (`set_input`); während eines Dialogs nicht
    input: bool,
    /// Zuletzt gewünschter Platz (`place`), auch ohne Steuerelement: zeigt Tests, wohin es käme
    #[cfg(test)]
    pub placed: Option<(i32, i32, i32, i32, bool)>,
    /// Zuletzt gewünschte Eingabefreigabe (`set_input`), auch ohne Steuerelement
    #[cfg(test)]
    pub input_wanted: Option<bool>,
    /// Dynamische Auflösung: neue Anzeige erst schicken, wenn sie sich eine Weile nicht ändert
    pending_desk: Option<(Desk, Instant)>,
    sent_desk: Desk,
    /// Was für Tastenfolgen noch ansteht, mit Zeitpunkt
    queued_keys: Vec<(Instant, Queued)>,
    /// Das Steuerelement hat Tasten abgelehnt (`take_keys_error`)
    keys_error: bool,
    /// Nur für Bildschirmfotos: nie ein Steuerelement, nie eine Verbindung, kein Fenster zeigen
    offline: bool,
    /// Steht das Sitzungsfenster im eigenen Vollbild (`set_fullscreen`)? Gilt auch für ein
    /// Steuerelement, das erst noch entsteht
    fullscreen: bool,
}

/// Taste für `send_keys`: Scancode (Satz 1), erweitert (E0), losgelassen
pub type Key = (u8, bool, bool);

/// Schritt einer anstehenden Tastenfolge
enum Queued {
    Focus,
    Keys(Vec<Key>),
}

/// Vor den Tasten braucht die Sitzung den Fokus. Erst nach einem Moment, damit das Menü, aus dem die
/// Folge kommt, zu ist (solange nimmt das Steuerelement keine Eingaben an), dann noch einer, bis er sitzt.
const FOCUS_AFTER: Duration = Duration::from_millis(250);
const KEYS_AFTER: Duration = Duration::from_millis(500);

/// Taste, wie `SendKeys` sie haben will: der Scancode selbst. Laut Doku wären es die Daten aus
/// `lParam` von WM_KEYDOWN, damit kommt aber nichts an (ausprobiert an einer echten Sitzung).
fn key_data(&(scan, ext, _): &Key) -> i32 {
    scan as i32 | if ext { 0x100 } else { 0 }
}

/// Tastendruck (runter und hoch) einer normalen Taste
pub fn tap(scan: u8) -> [Key; 2] {
    [(scan, false, false), (scan, false, true)]
}

impl RdpAx {
    pub fn pending(spec: LaunchSpec) -> Self {
        RdpAx {
            spec,
            hwnd: 0,
            disp: None,
            unk: None,
            ev: Rc::new(RefCell::new(Events::default())),
            advise: None,
            reported_connected: false,
            last: None,
            holes: Vec::new(),
            input: true,
            #[cfg(test)]
            placed: None,
            #[cfg(test)]
            input_wanted: None,
            pending_desk: None,
            queued_keys: Vec::new(),
            keys_error: false,
            sent_desk: Desk::default(),
            offline: false,
            fullscreen: false,
        }
    }

    /// Wie `pending`, aber ohne je zu verbinden: Sitzung für Bildschirmfotos (`REMOTEJECT_DIALOG=rdpdetached`).
    pub fn offline(spec: LaunchSpec) -> Self {
        let mut a = Self::pending(spec);
        a.offline = true;
        a
    }

    pub fn is_offline(&self) -> bool {
        self.offline
    }

    /// Fenster des Steuerelements, 0 solange es keins gibt.
    pub fn spec(&self) -> &LaunchSpec {
        &self.spec
    }

    pub fn hwnd(&self) -> Hwnd {
        self.hwnd
    }

    /// Tests: ein schlichtes Fenster steht für das Steuerelement (es entsteht dort nie eins)
    #[cfg(test)]
    pub fn set_test_hwnd(&mut self, h: Hwnd) {
        self.hwnd = h;
    }

    /// Steuerelement anlegen, einstellen und verbinden. `Ok(true)` = gerade angelegt.
    pub fn ensure(&mut self, host: Hwnd, r: (i32, i32, i32, i32)) -> Result<bool, String> {
        // Im Test und für Bildschirmfotos entsteht nie ein Steuerelement und keine Verbindung
        if self.disp.is_some() || self.offline || cfg!(test) {
            return Ok(false);
        }
        let s = match &self.spec.settings {
            ProtoSettings::Rdp(s) => s.clone(),
            _ => return Err(t("Keine RDP-Verbindung", "Not an RDP connection").into()),
        };
        unsafe {
            // STA für das Steuerelement; schon initialisiert ist auch recht
            if let Err(e) = OleInitialize(None) {
                debug(&format!("OleInitialize: {e}"));
            }
        }
        let (hwnd, unk) = create_control(host, r.2.max(200), r.3.max(200))?;
        self.hwnd = hwnd;
        let disp = client_dispatch(&unk).ok_or(t("Das RDP-Steuerelement bietet keine bekannte Schnittstelle (IMsRdpClient7 bis 10).", "The RDP control offers no known interface (IMsRdpClient7 to 10)."))?;
        self.advise = advise(&unk, self.ev.clone());
        self.unk = Some(unk);
        self.disp = Some(disp);
        self.configure(&s, (r.2, r.3))?;
        let disp = self.disp.as_ref().unwrap();
        call(disp, "Connect", &[]).map_err(|e| tf("Verbinden: {}", "Connect: {}", &[&e.to_string()]))?;
        Ok(true)
    }

    fn configure(&mut self, s: &RdpSettings, tab: (i32, i32)) -> Result<(), String> {
        let spec = &self.spec;
        let disp = self.disp.as_ref().unwrap();
        let unk = self.unk.as_ref().unwrap();
        let (w, h) = desktop_size(s, tab);
        let windows_user = crate::proto_rdp::is_windows_user(&spec.username);

        put(disp, "Server", Val::S(&spec.host))?;
        if !windows_user {
            let (user, domain) = split_user(&spec.username, &spec.domain);
            put(disp, "UserName", Val::S(&user))?;
            if !domain.is_empty() {
                let _ = put(disp, "Domain", Val::S(&domain));
            }
        }
        let _ = put(disp, "DesktopWidth", Val::I(w.clamp(200, 8192)));
        let _ = put(disp, "DesktopHeight", Val::I(h.clamp(200, 8192)));
        self.sent_desk = Desk { size: (w, h), scale: session_scale(spec.rdp_cfg.high_dpi, crate::winutil::window_dpi(self.hwnd)) };
        self.ev.borrow_mut().desktop = Some((w.clamp(200, 8192), h.clamp(200, 8192)));
        let _ = put(disp, "ColorDepth", Val::I(if s.color_depth == 0 { 32 } else { s.color_depth as i32 }));
        let _ = put(disp, "ConnectingText", Val::S(&format!("{} ...", spec.name)));

        if let Some(adv) = first_disp(disp, &["AdvancedSettings9", "AdvancedSettings8", "AdvancedSettings7", "AdvancedSettings6", "AdvancedSettings5"]) {
            let p = |n: &str, v: Val| {
                if let Err(e) = put(&adv, n, v) {
                    debug(&format!("AdvancedSettings.{n}: {e}"));
                }
            };
            if s.port != 0 {
                p("RDPPort", Val::I(s.port as i32));
            }
            let follows = follows_size(s);
            p("SmartSizing", Val::B(s.smart_sizing && !follows));
            p("Compress", Val::I((!s.disable_compression) as i32));
            p("BitmapPersistence", Val::I(s.bitmap_caching as i32));
            p("AuthenticationLevel", Val::I(match s.server_auth { 1 => 1, 2 => 2, _ => 0 }));
            p("RedirectClipboard", Val::B(s.clipboard));
            p("RedirectPrinters", Val::B(s.printers));
            p("RedirectPorts", Val::B(s.com_ports));
            p("RedirectSmartCards", Val::B(s.smartcards));
            p("RedirectDevices", Val::B(s.pnp_devices));
            p("RedirectPOSDevices", Val::B(false));
            p("RedirectDrives", Val::B(s.all_drives));
            p("AudioCaptureRedirectionMode", Val::B(s.audio_capture));
            p("ConnectToAdministerServer", Val::B(s.console));
            p("EnableAutoReconnect", Val::B(spec.rdp_cfg.auto_reconnect));
            p("NetworkConnectionType", Val::I(if s.auto_detect_quality { 7 } else { 6 }));
            p("BandwidthDetection", Val::B(true));
            // Die Leiste im Vollbild zeichnet Remoteject selbst (`fs_bar`): die des
            // Steuerelements ließ sich nicht auf einen anderen Monitor ziehen
            p("DisplayConnectionBar", Val::B(false));
            p("GrabFocusOnConnect", Val::B(true));
            // Vollbild stellt das Sitzungsfenster: das Steuerelement meldet nur den Wunsch
            // (`OnRequestGoFullScreen`), weiß aber, dass es im Vollbild ist (Tastenkombinationen)
            p("ContainerHandledFullScreen", Val::I(1));
            p("PerformanceFlags", Val::I(perf_flags(s)));
            if !s.keyboard_layout.trim().is_empty() {
                p("KeyBoardLayoutStr", Val::S(s.keyboard_layout.trim()));
            }
            let lb = s.load_balance();
            if !lb.is_empty() {
                // Wie in der .rdp-Datei, aber als Bytes mit CRLF im BSTR (so erwartet es der
                // Connection Broker vom Steuerelement)
                p("LoadBalanceInfo", Val::Bytes(lb_bytes(&lb)));
            }
            if !windows_user && !spec.password.is_empty() {
                // Auch hier, falls IMsTscNonScriptable fehlt
                p("ClearTextPassword", Val::S(&spec.password));
            }
        }
        unsafe {
            // Kennwort und Anmeldeverfahren über die nicht skriptbaren Schnittstellen
            if !windows_user && !spec.password.is_empty() {
                let pw = BSTR::from(spec.password.as_str());
                vcall(unk, &IID_NONSCRIPTABLE3, SLOT_CLEARTEXT_PASSWORD, |f, this| {
                    let f: extern "system" fn(*mut c_void, *const u16) -> HRESULT = std::mem::transmute(f);
                    f(this, pw.as_ptr())
                });
            }
            let nla = !s.disable_nla;
            vcall(unk, &IID_NONSCRIPTABLE3, SLOT_ENABLE_CREDSSP, |f, this| put_bool_fn(f, this, nla));
            // Ohne gespeichertes Kennwort fragt das Steuerelement selbst nach
            vcall(unk, &IID_NONSCRIPTABLE3, SLOT_PROMPT_FOR_CREDENTIALS, |f, this| put_bool_fn(f, this, false));
            vcall(unk, &IID_NONSCRIPTABLE5, SLOT_ALLOW_PROMPTING, |f, this| put_bool_fn(f, this, true));
            if !s.all_drives && !s.drives.is_empty() {
                select_drives(unk, &s.drives);
            }
            // Erweiterte Eigenschaften
            let ext = |name: &str, v: Val| {
                let mut var = make(&v);
                let n = BSTR::from(name);
                if !vcall(unk, &IID_EXTENDED, SLOT_EXT_PUT_PROPERTY, |f, this| {
                    let f: extern "system" fn(*mut c_void, *const u16, *const VARIANT) -> HRESULT = std::mem::transmute(f);
                    f(this, n.as_ptr(), &var)
                }) {
                    debug(&format!("ExtendedSettings.{name} abgelehnt"));
                }
                let _ = VariantClear(&mut var);
            };
            if s.restricted_admin {
                ext("RestrictedLogon", Val::B(true));
                ext("DisableCredentialsDelegation", Val::B(true));
            }
            if s.remote_guard {
                ext("RedirectedAuthentication", Val::B(true));
                ext("DisableCredentialsDelegation", Val::B(true));
            }
            // WebAuthn (Windows Hello, Sicherheitsschlüssel) wie "redirectwebauthn" der .rdp-Datei
            ext("RedirectWebAuthn", Val::B(s.webauthn));
            if s.entra_auth {
                ext("EnableRdsAadAuth", Val::B(true));
            }
            if spec.rdp_cfg.high_dpi {
                let (desk, dev) = self.sent_desk.scale;
                debug(&format!("Skalierung an den Server: {desk} % (Gerät {dev})"));
                ext("DesktopScaleFactor", Val::U(desk));
                ext("DeviceScaleFactor", Val::U(dev));
            }
        }
        // Tastenkombinationen, Ton und Startprogramm stehen in den SecuredSettings
        if let Some(sec) = first_disp(disp, &["SecuredSettings3", "SecuredSettings2", "SecuredSettings"]) {
            let p = |n: &str, v: Val| {
                if let Err(e) = put(&sec, n, v) {
                    debug(&format!("SecuredSettings.{n}: {e}"));
                }
            };
            p("KeyboardHookMode", Val::I(where3(s.keyboard_hook)));
            p("AudioRedirectionMode", Val::I(where3(s.sound)));
            if s.start_program_enabled && !s.start_program.trim().is_empty() {
                p("StartProgram", Val::S(&s.start_program));
                p("WorkDir", Val::S(&s.start_dir));
            }
        }
        // Gateway (Werte wie in der .rdp-Datei, proto_rdp::build_rdp_file)
        if let Some(tr) = first_disp(disp, &["TransportSettings4", "TransportSettings3", "TransportSettings2"]) {
            let p = |n: &str, v: Val| {
                if let Err(e) = put(&tr, n, v) {
                    debug(&format!("TransportSettings.{n}: {e}"));
                }
            };
            match s.gateway {
                GatewayMode::None => {
                    p("GatewayUsageMethod", Val::I(0));
                    p("GatewayProfileUsageMethod", Val::I(1));
                }
                GatewayMode::Auto => {
                    if !s.gateway_server.trim().is_empty() {
                        p("GatewayHostname", Val::S(&s.gateway_server));
                    }
                    p("GatewayUsageMethod", Val::I(if s.gateway_bypass_local { 2 } else { 3 }));
                    p("GatewayProfileUsageMethod", Val::I(1));
                }
                GatewayMode::Specified => {
                    p("GatewayHostname", Val::S(&s.gateway_server));
                    p("GatewayUsageMethod", Val::I(1));
                    p("GatewayProfileUsageMethod", Val::I(1));
                    p("GatewayCredsSource", Val::I(4));
                    p("GatewayCredSharing", Val::I((!s.gateway_own_creds) as i32));
                    if s.gateway_own_creds {
                        let (gu, gd) = split_user(&s.gateway_user, &s.gateway_domain);
                        if !gu.is_empty() {
                            p("GatewayUsername", Val::S(&gu));
                        }
                        if !gd.is_empty() {
                            p("GatewayDomain", Val::S(&gd));
                        }
                        if !s.gateway_password.is_empty() {
                            p("GatewayPassword", Val::S(&s.gateway_password));
                        }
                    }
                }
            }
        }
        // Entsteht das Steuerelement schon im eigenen Vollbild (Art "Vollbild"), weiß es das gleich
        if self.fullscreen {
            let _ = put(disp, "FullScreen", Val::B(true));
        }
        Ok(())
    }

    /// Tastaturfokus in die Sitzung: das Eingabefenster des Steuerelements, solange es fehlt
    /// (noch nicht verbunden) den Container.
    pub fn focus(&self) {
        if self.hwnd != 0 {
            let input = crate::winutil::find_descendant(self.hwnd, "IHWindowClass");
            crate::winutil::focus(input.unwrap_or(self.hwnd));
        }
    }

    /// Steuerelement in ein anderes Fenster hängen (Hauptfenster oder eigenes Fenster der Sitzung).
    /// Es bleibt unsichtbar, bis `place` es im neuen Fenster an seinen Platz setzt.
    pub fn reparent(&mut self, parent: Hwnd) {
        // Löcher und Eingabesperre gelten nur im Tab: im eigenen Fenster nimmt sie niemand zurück
        self.set_holes(Vec::new());
        self.set_input(true);
        self.last = None;
        if self.hwnd != 0 {
            crate::winutil::reparent(self.hwnd, parent);
        }
    }

    /// Flächen offener Menüs über der Sitzung (`holes_in`) aus dem Steuerelement ausschneiden, damit
    /// sie sichtbar sind; die Sitzung bleibt drumherum sichtbar. Nur bei Änderung.
    pub fn set_holes(&mut self, holes: Vec<(i32, i32, i32, i32)>) {
        if self.hwnd == 0 || holes == self.holes {
            return;
        }
        let (w, h) = self.last.map(|l| (l.2, l.3)).unwrap_or((1, 1));
        crate::winutil::set_holes(self.hwnd, w, h, &holes);
        self.holes = holes;
    }

    /// Eingaben an die Sitzung zulassen oder (während eines Dialogs) sperren. Nur bei Änderung.
    pub fn set_input(&mut self, on: bool) {
        #[cfg(test)]
        {
            self.input_wanted = Some(on);
        }
        if self.hwnd == 0 || on == self.input {
            return;
        }
        crate::winutil::enable(self.hwnd, on);
        self.input = on;
    }

    /// Position in physischen Pixeln relativ zur Innenfläche des Fensters, in dem das Steuerelement
    /// hängt (Hauptfenster oder eigenes Fenster).
    pub fn place(&mut self, r: (i32, i32, i32, i32), visible: bool) {
        #[cfg(test)]
        {
            self.placed = Some((r.0, r.1, r.2, r.3, visible));
        }
        if self.hwnd == 0 {
            return;
        }
        let key = (r.0, r.1, r.2, r.3, visible);
        // Nicht nur dem Gemerkten trauen: macht sich das Steuerelement selbst sichtbar (etwa beim
        // Verbinden), läge es sonst über Menüs und dem aufgeklappten Baum, bis ein Tabwechsel die
        // Sichtbarkeit neu setzt
        let shown = crate::winutil::is_visible(self.hwnd);
        if needs_place(self.last, key, shown) {
            if self.last == Some(key) {
                debug(&format!("Sichtbarkeit wich ab: Fenster {shown}, gewollt {visible}"));
            }
            self.last = Some(key);
            crate::winutil::place(self.hwnd, r.0, r.1, r.2, r.3, visible);
        }
        // Dynamische Auflösung und Art "Vollbild": die Gegenstelle an die Größe von Tab, Fenster
        // bzw. Monitor anpassen. Beim Wechsel ins Vollbild schickt `fit_fullscreen` die
        // Monitorgröße sofort und merkt sie in `sent_desk`, hier geht sie dann nicht nochmal raus
        let follows = matches!(&self.spec.settings, ProtoSettings::Rdp(s) if follows_size(s));
        if follows && visible && self.ev.borrow().logged_in {
            let desk = self.desk((r.2, r.3));
            if desk != self.sent_desk {
                match self.pending_desk {
                    Some((p, at)) if p == desk => {
                        if at.elapsed() >= Duration::from_millis(400) {
                            self.update_display(desk);
                        }
                    }
                    _ => self.pending_desk = Some((desk, Instant::now())),
                }
            }
        }
    }

    /// Gewünschte Anzeige bei der Größe `size` auf dem Monitor, auf dem die Sitzung gerade steht.
    fn desk(&self, size: (i32, i32)) -> Desk {
        Desk { size, scale: session_scale(self.spec.rdp_cfg.high_dpi, crate::winutil::window_dpi(self.hwnd)) }
    }

    fn update_display(&mut self, d: Desk) {
        self.sent_desk = d;
        self.pending_desk = None;
        let ((w, h), (desk, dev)) = (d.size, d.scale);
        // Vor dem Aufruf: was das Steuerelement danach meldet, gilt
        let before = self.ev.borrow_mut().desktop.replace((w.max(200), h.max(200)));
        let Some(disp) = &self.disp else { return };
        debug(&format!("Anzeige an den Server: {w}x{h}, {desk} %"));
        let args = [Val::I(w.max(200)), Val::I(h.max(200)), Val::I(w), Val::I(h), Val::I(0), Val::U(desk), Val::U(dev)];
        if let Err(e) = call(disp, "UpdateSessionDisplaySettings", &args) {
            debug(&format!("UpdateSessionDisplaySettings: {e}"));
            self.ev.borrow_mut().desktop = before;
        }
    }

    /// Tasten direkt in die Remote-Sitzung schicken (Scancodes über das Steuerelement), nie an den
    /// eigenen Rechner. Ohne Tastaturfokus in der Sitzung kommt nichts an (`queue_keys`).
    fn send_keys(&self, keys: &[Key]) -> bool {
        let Some(unk) = self.unk.as_ref().filter(|_| self.ev.borrow().logged_in) else { return false };
        // Höchstens 20 Tasten je Aufruf
        for chunk in keys.chunks(20) {
            let ups: Vec<i16> = chunk.iter().map(|k| if k.2 { -1 } else { 0 }).collect();
            let data: Vec<i32> = chunk.iter().map(key_data).collect();
            // SAFETY: Platz 14 ist SendKeys(numKeys, *VARIANT_BOOL, *LONG) laut Typbibliothek
            let ok = unsafe {
                vcall(unk, &IID_NONSCRIPTABLE, SLOT_SEND_KEYS, |f, this| {
                    let f: unsafe extern "system" fn(*mut c_void, i32, *const i16, *const i32) -> HRESULT = std::mem::transmute(f);
                    f(this, chunk.len() as i32, ups.as_ptr(), data.as_ptr())
                })
            };
            if !ok {
                return false;
            }
        }
        true
    }

    /// Fokus in die Sitzung, danach die Tasten, jede Gruppe `after` nach der ersten (abgearbeitet in
    /// `poll`).
    fn queue_keys(&mut self, keys: Vec<(Duration, Vec<Key>)>) {
        let now = Instant::now();
        self.queued_keys.push((now + FOCUS_AFTER, Queued::Focus));
        self.queued_keys.extend(keys.into_iter().map(|(after, k)| (now + KEYS_AFTER + after, Queued::Keys(k))));
        self.flush_due_keys();
    }

    /// Hat das Steuerelement seit dem letzten Aufruf Tasten abgelehnt?
    pub fn take_keys_error(&mut self) -> bool {
        std::mem::take(&mut self.keys_error)
    }

    /// Tastenfolge mit Pausen: Schritte werden zum jeweiligen Zeitpunkt in `poll` geschickt.
    pub fn send_steps(&mut self, steps: Vec<crate::tabs::keyseq::Step>) -> bool {
        if self.unk.is_none() || !self.ev.borrow().logged_in {
            return false;
        }
        let mut at = Duration::ZERO;
        let mut keys = Vec::new();
        for st in steps {
            match st {
                crate::tabs::keyseq::Step::Keys(k) => keys.push((at, k)),
                crate::tabs::keyseq::Step::Wait(ms) => at += Duration::from_millis(ms),
            }
        }
        self.queue_keys(keys);
        true
    }

    /// Fällige Tastenfolgen schicken; für die nächste ein Bild anfordern (sonst ruht die Schleife).
    fn flush_due_keys(&mut self) {
        let now = Instant::now();
        if self.queued_keys.iter().any(|(at, _)| *at <= now) {
            let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.queued_keys).into_iter().partition(|(at, _)| *at <= now);
            self.queued_keys = rest;
            for (_, q) in due {
                match q {
                    Queued::Focus => self.focus(),
                    Queued::Keys(keys) => {
                        if !self.send_keys(&keys) {
                            self.keys_error = true;
                        }
                    }
                }
            }
        }
        if let (Some(next), Some(ctx)) = (self.queued_keys.iter().map(|(at, _)| *at).min(), crate::web::WAKE.get()) {
            ctx.request_repaint_after(next.saturating_duration_since(now));
        }
    }

    /// Abmelden per Tastatur in der Sitzung: Win+R, dann "logoff" und Enter. "logoff" statt
    /// "shutdown /l": Scancodes sind Tastenpositionen, "/" liegt auf deutscher und US-Tastatur
    /// woanders, die Buchstaben l, o, g, f überall gleich.
    pub fn logoff_by_keyboard(&mut self) -> bool {
        const WIN: u8 = 0x5B;
        const R: u8 = 0x13;
        if self.unk.is_none() || !self.ev.borrow().logged_in {
            return false;
        }
        let mut word: Vec<Key> = Vec::new();
        for scan in [0x26, 0x18, 0x22, 0x18, 0x21, 0x21, 0x1C] {
            word.extend(tap(scan));
        }
        let run = vec![(WIN, true, false), (R, false, false), (R, false, true), (WIN, true, true)];
        self.queue_keys(vec![(Duration::ZERO, run), (Duration::from_millis(1200), word)]);
        true
    }

    /// Zustand nach den Ereignissen des Steuerelements.
    /// `frame` = Fenster, in dem das Steuerelement gerade hängt: "Minimieren" der Verbindungsleiste
    /// minimiert dieses (Hauptfenster oder eigenes Fenster).
    pub fn poll(&mut self, frame: Hwnd) -> AxState {
        self.flush_due_keys();
        // "Verbunden" erst nach der Anmeldung (`OnLoginComplete`): ohne NLA kommt `OnConnected`
        // schon vor der Anmeldemaske des Servers. Zu sehen und zu bedienen ist die Sitzung vorher
        let (connected, disc, fatal, minimize) = {
            let mut ev = self.ev.borrow_mut();
            let m = std::mem::take(&mut ev.minimize);
            (ev.logged_in || ev.reached.is_some_and(|t| t.elapsed() >= LOGIN_WAIT), ev.disconnected, ev.fatal, m)
        };
        if minimize {
            crate::winutil::minimize(frame);
        }
        if let Some(code) = fatal {
            return AxState::Closed(Some(tf("Schwerer Fehler im RDP-Steuerelement ({})", "Fatal error in the RDP control ({})", &[&code.to_string()])));
        }
        if let Some(reason) = disc {
            return AxState::Closed(self.disconnect_error(reason));
        }
        if connected && !self.reported_connected {
            self.reported_connected = true;
            return AxState::Connected;
        }
        if self.reported_connected {
            AxState::Running
        } else {
            AxState::Connecting
        }
    }

    /// Nach dem Ende nicht von selbst neu verbinden: der Server hat die Anmeldung abgelehnt, oder die
    /// Sitzung endete an seiner Anmeldemaske. Jeder weitere Versuch mit demselben Kennwort zählte
    /// gegen das Konto. Eine angemeldete Sitzung, die abreißt (Neustart des Servers), darf wieder.
    pub fn no_retry(&self) -> bool {
        let ev = self.ev.borrow();
        !ev.logged_in && !self.reported_connected && (ev.reached.is_some() || ev.disconnected.is_some_and(login_refused))
    }

    /// Fehlertext zu einem Trenngrund, `None` bei normalem Ende (selbst getrennt, abgemeldet).
    fn disconnect_error(&self, reason: i32) -> Option<String> {
        let disp = self.disp.as_ref()?;
        let ext = get_i32(disp, "ExtendedDisconnectReason").unwrap_or(0);
        debug(&format!("getrennt: Grund {reason}, erweitert {ext}"));
        // Grund 1 lokal getrennt, 2 von der Gegenstelle durch den Benutzer, 3 durch den Server.
        // Erweitert (ExtendedDisconnectReasonCode): 0 keiner, 1/2 per API getrennt bzw. abgemeldet,
        // 11/12 Trennen bzw. Abmelden durch den Benutzer; 3 bis 10 sind Ablehnungen des Servers
        // (Leerlauf, Anmeldezeit, verdrängt, Speicher, verweigert, Rechte, neue Anmeldung nötig)
        if matches!(reason, 0..=3) && matches!(ext, 0 | 1 | 2 | 11 | 12) {
            return None;
        }
        let text = match call(disp, "GetErrorDescription", &[Val::U(reason as u32), Val::I(ext)]) {
            Ok(v) => var_string(&v),
            Err(_) => None,
        };
        Some(match text.filter(|t| !t.trim().is_empty()) {
            Some(t) => t,
            None => tf("Die Verbindung wurde getrennt (Grund {}, erweitert {}).", "The connection was closed (reason {}, extended {}).", &[&reason.to_string(), &ext.to_string()]),
        })
    }

    /// Trennen; das Ende meldet `poll` über das Ereignis.
    pub fn disconnect(&mut self) -> bool {
        let Some(disp) = &self.disp else { return false };
        let connected = get_i32(disp, "Connected").unwrap_or(0);
        if connected == 0 {
            return false;
        }
        call(disp, "Disconnect", &[]).is_ok()
    }

    /// Beenden ohne Ereignis (noch nicht verbunden oder Trennen nicht möglich): `poll` meldet
    /// beim nächsten Mal das Ende.
    pub fn abort(&mut self) {
        self.ev.borrow_mut().disconnected.get_or_insert(1);
    }

    /// Auflösung der Sitzung am Server, sobald sie angemeldet ist.
    pub fn resolution(&self) -> Option<(i32, i32)> {
        let ev = self.ev.borrow();
        ev.desktop.filter(|_| ev.logged_in)
    }

    /// Wird das Bild der Sitzung auf die Fläche gestreckt ("Auflösung anpassen")?
    pub fn stretches(&self) -> bool {
        matches!(&self.spec.settings, ProtoSettings::Rdp(s) if s.smart_sizing && !follows_size(s))
    }

    /// Bildschirmfotos und Tests: angemeldet mit dieser Auflösung
    pub fn set_demo_resolution(&mut self, size: (i32, i32)) {
        let mut ev = self.ev.borrow_mut();
        ev.logged_in = true;
        ev.desktop = Some(size);
    }

    /// Dem Steuerelement sagen, ob es im Vollbild ist (das Sitzungsfenster stellt es selbst). Ohne
    /// Steuerelement gemerkt für `configure`.
    pub fn set_fullscreen(&mut self, on: bool) {
        self.fullscreen = on;
        if let Some(disp) = &self.disp {
            if let Err(e) = put(disp, "FullScreen", Val::B(on)) {
                debug(&format!("FullScreen {on}: {e}"));
            }
        }
    }

    /// Wunsch des Steuerelements (Strg+Alt+Pause): ins Vollbild (`true`) oder heraus.
    pub fn take_fullscreen_request(&mut self) -> Option<bool> {
        self.ev.borrow_mut().fullscreen_request.take()
    }

    /// Vollbild auf einem Monitor der Größe `size` begonnen: die Gegenstelle anpassen, wenn sie
    /// anders groß oder anders skaliert ist (nur Art "Vollbild", nur angemeldet).
    pub fn fit_fullscreen(&mut self, size: (i32, i32)) {
        if !self.ev.borrow().logged_in {
            return;
        }
        let ProtoSettings::Rdp(s) = &self.spec.settings else { return };
        let desk = self.desk(size);
        if fullscreen_resize(s, self.sent_desk, desk) {
            self.update_display(desk);
        }
    }

    /// Tests: Wunsch des Steuerelements nachstellen (Strg+Alt+Pause)
    #[cfg(test)]
    pub fn set_test_fullscreen_request(&mut self, go: bool) {
        self.ev.borrow_mut().fullscreen_request = Some(go);
    }

    #[cfg(test)]
    pub fn fullscreen_flag(&self) -> bool {
        self.fullscreen
    }

    /// Tests: Sitzung gilt als angemeldet (`OnLoginComplete`)
    #[cfg(test)]
    pub fn set_test_logged_in(&mut self) {
        self.ev.borrow_mut().logged_in = true;
    }

    /// Tests: zuletzt an die Gegenstelle geschickte Größe und die, die gerade abwartet
    #[cfg(test)]
    pub fn test_sizes(&self) -> ((i32, i32), Option<(i32, i32)>) {
        (self.sent_desk.size, self.pending_desk.map(|p| p.0.size))
    }
}

impl Drop for RdpAx {
    fn drop(&mut self) {
        if let Some((cp, cookie)) = self.advise.take() {
            unsafe {
                let _ = cp.Unadvise(cookie);
            }
        }
        if let Some(disp) = &self.disp {
            if get_i32(disp, "Connected").unwrap_or(0) != 0 {
                let _ = call(disp, "Disconnect", &[]);
            }
        }
        self.disp = None;
        self.unk = None;
        if self.hwnd != 0 {
            crate::winutil::destroy_window(self.hwnd);
        }
    }
}

fn where3(w: Where3) -> i32 {
    match w {
        Where3::Local => 0,
        Where3::Remote => 1,
        Where3::Third => 2,
    }
}

/// TS_PERF_*-Bits wie die "disable ..."-Zeilen der .rdp-Datei.
fn perf_flags(s: &RdpSettings) -> i32 {
    let mut f = 0;
    if !s.background {
        f |= 0x1;
    }
    if !s.show_drag_contents {
        f |= 0x2;
    }
    if !s.menu_animations {
        f |= 0x4;
    }
    if !s.themes {
        f |= 0x8;
    }
    if s.font_smoothing {
        f |= 0x80;
    }
    f
}

/// Benutzer und Domäne getrennt: "DOM\user" -> (user, DOM), "user@dom" bleibt ganz.
fn split_user(user: &str, domain: &str) -> (String, String) {
    if let Some((d, u)) = user.split_once('\\') {
        return (u.to_string(), d.to_string());
    }
    (user.to_string(), if user.contains('@') { String::new() } else { domain.trim().to_string() })
}

/// Steuerelement neu setzen? Bei anderer Lage oder Sichtbarkeit als zuletzt gesetzt, und wenn das
/// Fenster gerade anders sichtbar ist als gewollt.
fn needs_place(last: Option<(i32, i32, i32, i32, bool)>, key: (i32, i32, i32, i32, bool), shown: bool) -> bool {
    last != Some(key) || shown != key.4
}

pub(crate) fn debug(msg: &str) {
    if std::env::var_os("REMOTEJECT_DEBUG").is_some() {
        eprintln!("rdp_ax: {msg}");
    }
}

// ---------------------------------------------------------------------------
// Steuerelement anlegen (AtlAxWin aus atl.dll)

/// Steuerelement selbst anlegen (so gibt es einen echten Fehlercode; AtlAxWin mit Klassen-ID als
/// Fenstertext weicht bei einem Fehler still auf einen Webbrowser aus) und in ein AtlAxWin-Fenster
/// hängen.
fn create_control(host: Hwnd, w: i32, h: i32) -> Result<(Hwnd, IUnknown), String> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS};
    type InitFn = unsafe extern "system" fn() -> i32;
    type AttachFn = unsafe extern "system" fn(*mut c_void, isize, *mut *mut c_void) -> HRESULT;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    unsafe {
        let atl = LoadLibraryExW(wide("atl.dll").as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if atl.is_null() {
            return Err(t("atl.dll fehlt, das RDP-Steuerelement lässt sich nicht einbetten", "atl.dll is missing, the RDP control cannot be embedded").into());
        }
        let (Some(init), Some(attach)) = (GetProcAddress(atl, c"AtlAxWinInit".as_ptr() as _), GetProcAddress(atl, c"AtlAxAttachControl".as_ptr() as _)) else {
            return Err(t("atl.dll ohne AtlAxWinInit/AtlAxAttachControl", "atl.dll without AtlAxWinInit/AtlAxAttachControl").into());
        };
        let init: InitFn = std::mem::transmute(init);
        let attach: AttachFn = std::mem::transmute(attach);
        init();
        let mut last = String::new();
        for (n, clsid) in CLSIDS {
            let unk: IUnknown = match CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER) {
                Ok(u) => u,
                Err(e) => {
                    debug(&format!("MsRdpClient{n}: {e}"));
                    last = e.to_string();
                    continue;
                }
            };
            let class = wide("AtlAxWin");
            let empty = wide("");
            let hwnd = CreateWindowExW(0, class.as_ptr(), empty.as_ptr(), WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS, 0, 0, w, h, host as _, std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null());
            if hwnd.is_null() {
                return Err(t("Fenster für das RDP-Steuerelement ließ sich nicht anlegen", "The window for the RDP control could not be created").into());
            }
            let hr = attach(unk.as_raw(), hwnd as isize, std::ptr::null_mut());
            if hr.is_err() {
                debug(&format!("MsRdpClient{n} einhängen: {hr:?}"));
                last = format!("{hr:?}");
                DestroyWindow(hwnd);
                continue;
            }
            debug(&format!("Steuerelement MsRdpClient{n}"));
            return Ok((hwnd as Hwnd, unk));
        }
        Err(tf("Das RDP-Steuerelement (mstscax.dll) ließ sich nicht anlegen: {}", "The RDP control (mstscax.dll) could not be created: {}", &[&last]))
    }
}

/// IDispatch über die neueste vorhandene IMsRdpClientN-Schnittstelle.
fn client_dispatch(unk: &IUnknown) -> Option<IDispatch> {
    IID_CLIENTS.iter().find_map(|iid| unsafe {
        let mut p: *mut c_void = std::ptr::null_mut();
        if unk.query(iid, &mut p).is_ok() && !p.is_null() {
            debug(&format!("Schnittstelle {iid:?}"));
            // Duale Schnittstelle: die ersten Plätze sind die von IDispatch
            Some(IDispatch::from_raw(p))
        } else {
            None
        }
    })
}

fn advise(unk: &IUnknown, ev: Rc<RefCell<Events>>) -> Option<(windows::Win32::System::Com::IConnectionPoint, u32)> {
    unsafe {
        let cpc: IConnectionPointContainer = unk.cast().ok()?;
        let cp = cpc.FindConnectionPoint(&IMsTscAxEvents::IID).ok()?;
        let sink: IMsTscAxEvents = Sink { ev }.into();
        let sink: IUnknown = sink.cast().ok()?;
        match cp.Advise(&sink) {
            Ok(cookie) => Some((cp, cookie)),
            Err(e) => {
                debug(&format!("Ereignisse: {e}"));
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Vtable-Aufrufe für Schnittstellen ohne IDispatch

/// Fragt `iid` ab und ruft Platz `slot` über `f(fn, this)` auf. `false`, wenn es die
/// Schnittstelle nicht gibt oder der Aufruf scheitert.
unsafe fn vcall(unk: &IUnknown, iid: &GUID, slot: usize, f: impl FnOnce(*const c_void, *mut c_void) -> HRESULT) -> bool {
    unsafe {
        let mut p: *mut c_void = std::ptr::null_mut();
        if unk.query(iid, &mut p).is_err() || p.is_null() {
            debug(&format!("Schnittstelle {iid:?} fehlt"));
            return false;
        }
        let vtbl = *(p as *const *const *const c_void);
        let hr = f(*vtbl.add(slot), p);
        release(p);
        if hr.is_err() {
            debug(&format!("{iid:?} Platz {slot}: {hr:?}"));
        }
        hr.is_ok()
    }
}

unsafe fn release(p: *mut c_void) {
    unsafe {
        let vtbl = *(p as *const *const *const c_void);
        let rel: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
        rel(p);
    }
}

unsafe fn put_bool_fn(f: *const c_void, this: *mut c_void, v: bool) -> HRESULT {
    unsafe {
        let f: extern "system" fn(*mut c_void, VARIANT_BOOL) -> HRESULT = std::mem::transmute(f);
        f(this, VARIANT_BOOL(if v { -1 } else { 0 }))
    }
}

/// Nur die ausgewählten Laufwerke umleiten (IMsRdpDriveCollection).
unsafe fn select_drives(unk: &IUnknown, wanted: &[String]) {
    let wanted: Vec<String> = wanted.iter().map(|d| d.trim_end_matches(['\\', ':']).to_uppercase()).collect();
    unsafe {
        let mut coll: *mut c_void = std::ptr::null_mut();
        let ok = vcall(unk, &IID_NONSCRIPTABLE3, SLOT_DRIVE_COLLECTION, |f, this| {
            let f: extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT = std::mem::transmute(f);
            f(this, &mut coll)
        });
        if !ok || coll.is_null() {
            return;
        }
        let vt = *(coll as *const *const *const c_void);
        let rescan: extern "system" fn(*mut c_void, VARIANT_BOOL) -> HRESULT = std::mem::transmute(*vt.add(SLOT_DRIVES_RESCAN));
        let by_index: extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT = std::mem::transmute(*vt.add(SLOT_DRIVES_BY_INDEX));
        let count: extern "system" fn(*mut c_void, *mut u32) -> HRESULT = std::mem::transmute(*vt.add(SLOT_DRIVES_COUNT));
        let _ = rescan(coll, VARIANT_BOOL(0));
        let mut n = 0u32;
        let _ = count(coll, &mut n);
        for i in 0..n {
            let mut drive: *mut c_void = std::ptr::null_mut();
            if by_index(coll, i, &mut drive).is_err() || drive.is_null() {
                continue;
            }
            let dv = *(drive as *const *const *const c_void);
            let name_fn: extern "system" fn(*mut c_void, *mut *mut u16) -> HRESULT = std::mem::transmute(*dv.add(SLOT_DRIVE_NAME));
            let put_state: extern "system" fn(*mut c_void, VARIANT_BOOL) -> HRESULT = std::mem::transmute(*dv.add(SLOT_DRIVE_PUT_STATE));
            let mut raw: *mut u16 = std::ptr::null_mut();
            if name_fn(drive, &mut raw).is_ok() && !raw.is_null() {
                let name = BSTR::from_raw(raw).to_string();
                let letter = name.trim_end_matches(['\\', ':']).to_uppercase();
                let on = wanted.iter().any(|w| letter.starts_with(w.as_str()));
                let _ = put_state(drive, VARIANT_BOOL(if on { -1 } else { 0 }));
            }
            release(drive);
        }
        release(coll);
    }
}

// ---------------------------------------------------------------------------
// IDispatch über Namen

enum Val<'a> {
    B(bool),
    I(i32),
    U(u32),
    S(&'a str),
    /// Bytes unverändert im BSTR (`SysAllocStringByteLen`)
    Bytes(Vec<u8>),
}

/// `loadbalanceinfo` für das Steuerelement: Text mit CRLF als Bytes (nicht UTF-16).
fn lb_bytes(v: &str) -> Vec<u8> {
    format!("{v}\r\n").into_bytes()
}

fn make(v: &Val) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        match v {
            Val::B(b) => {
                inner.vt = VT_BOOL;
                inner.Anonymous.boolVal = VARIANT_BOOL(if *b { -1 } else { 0 });
            }
            Val::I(i) => {
                inner.vt = VT_I4;
                inner.Anonymous.lVal = *i;
            }
            Val::U(u) => {
                // Wirklich vorzeichenlos: `DesktopScaleFactor` und `DeviceScaleFactor` nehmen VT_I4
                // nicht an (E_FAIL), die Skalierung käme nie beim Server an
                inner.vt = VT_UI4;
                inner.Anonymous.ulVal = *u;
            }
            Val::S(s) => {
                inner.vt = VT_BSTR;
                inner.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(*s));
            }
            Val::Bytes(b) => {
                inner.vt = VT_BSTR;
                inner.Anonymous.bstrVal = ManuallyDrop::new(windows::Win32::Foundation::SysAllocStringByteLen(Some(b)));
            }
        }
    }
    var
}

fn var_i32(v: &VARIANT) -> Option<i32> {
    unsafe {
        let inner = &*v.Anonymous.Anonymous;
        match inner.vt {
            VT_I4 => Some(inner.Anonymous.lVal),
            VT_UI4 => Some(inner.Anonymous.ulVal as i32),
            VT_I2 => Some(inner.Anonymous.iVal as i32),
            VT_BOOL => Some(if inner.Anonymous.boolVal.0 != 0 { 1 } else { 0 }),
            _ => None,
        }
    }
}

fn var_string(v: &VARIANT) -> Option<String> {
    unsafe {
        let inner = &*v.Anonymous.Anonymous;
        (inner.vt == VT_BSTR).then(|| inner.Anonymous.bstrVal.to_string())
    }
}

/// Ein VARIANT, das beim Verlassen freigegeben wird.
struct Owned(VARIANT);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

impl std::ops::Deref for Owned {
    type Target = VARIANT;
    fn deref(&self) -> &VARIANT {
        &self.0
    }
}

fn dispid(d: &IDispatch, name: &str) -> Result<i32, String> {
    let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let p = PCWSTR(w.as_ptr());
    let mut id = 0i32;
    unsafe { d.GetIDsOfNames(&GUID::zeroed(), &p, 1, 0x0400, &mut id) }.map_err(|e| format!("{name} unbekannt ({e})"))?;
    Ok(id)
}

fn invoke(d: &IDispatch, name: &str, flags: DISPATCH_FLAGS, args: &[Val]) -> Result<Owned, String> {
    let id = dispid(d, name)?;
    // Argumente in umgekehrter Reihenfolge
    let mut vars: Vec<VARIANT> = args.iter().rev().map(make).collect();
    let mut named = DISPID_PROPERTYPUT;
    let put = flags == DISPATCH_PROPERTYPUT;
    let params = DISPPARAMS {
        rgvarg: if vars.is_empty() { std::ptr::null_mut() } else { vars.as_mut_ptr() },
        rgdispidNamedArgs: if put { &mut named } else { std::ptr::null_mut() },
        cArgs: vars.len() as u32,
        cNamedArgs: put as u32,
    };
    let mut result = Owned(VARIANT::default());
    let r = unsafe { d.Invoke(id, &GUID::zeroed(), 0x0400, flags, &params, Some(&mut result.0 as *mut VARIANT), None, None) };
    for v in vars.iter_mut() {
        unsafe {
            let _ = VariantClear(v);
        }
    }
    r.map_err(|e| format!("{name}: {e}"))?;
    Ok(result)
}

fn put(d: &IDispatch, name: &str, v: Val) -> Result<(), String> {
    invoke(d, name, DISPATCH_PROPERTYPUT, &[v]).map(|_| ())
}

fn call(d: &IDispatch, name: &str, args: &[Val]) -> Result<Owned, String> {
    invoke(d, name, DISPATCH_METHOD, args)
}

fn get_i32(d: &IDispatch, name: &str) -> Option<i32> {
    let v = invoke(d, name, DISPATCH_PROPERTYGET | DISPATCH_METHOD, &[]).ok()?;
    var_i32(&v)
}

fn get_disp(d: &IDispatch, name: &str) -> Option<IDispatch> {
    let v = invoke(d, name, DISPATCH_PROPERTYGET | DISPATCH_METHOD, &[]).ok()?;
    unsafe {
        let inner = &*v.Anonymous.Anonymous;
        if inner.vt == VT_DISPATCH {
            (*inner.Anonymous.pdispVal).clone()
        } else {
            None
        }
    }
}

/// Die erste vorhandene von mehreren Unterschnittstellen (AdvancedSettings9, 8, ...).
fn first_disp(d: &IDispatch, names: &[&str]) -> Option<IDispatch> {
    names.iter().find_map(|n| get_disp(d, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_balance_info_as_bytes_with_crlf() {
        let v = Owned(make(&Val::Bytes(lb_bytes("tsv://x.1.Buero"))));
        unsafe {
            let b = &v.Anonymous.Anonymous.Anonymous.bstrVal;
            let n = windows::Win32::Foundation::SysStringByteLen(&**b) as usize;
            assert_eq!(std::slice::from_raw_parts(b.as_ptr() as *const u8, n), b"tsv://x.1.Buero\r\n");
        }
    }

    /// Einfache Scancodes statt `lParam`, und vor den Tasten kommt immer der Fokus.
    #[test]
    fn keys_are_plain_scancodes_after_focus() {
        assert_eq!([(29, false, false), (56, false, false), (29, false, true)].iter().map(key_data).collect::<Vec<_>>(), [0x1D, 0x38, 0x1D]);
        let (_g, mut app) = crate::testutil::demo_app("rdp-keys", None);
        let c = app.conns.iter().find(|c| c.protocol == crate::model::Protocol::Rdp).cloned().unwrap();
        let mut ax = RdpAx::pending(app.build_spec(&c, None));
        ax.queue_keys(vec![(Duration::ZERO, vec![(29, false, false)]), (Duration::from_millis(700), vec![(29, false, true)])]);
        assert!(matches!(ax.queued_keys[0].1, Queued::Focus) && ax.queued_keys.len() == 3);
        assert!(ax.queued_keys[0].0 < ax.queued_keys[1].0 && ax.queued_keys[1].0 < ax.queued_keys[2].0);
        assert!(!ax.take_keys_error(), "noch nichts fällig");
        // Ohne verbundenes Steuerelement: fällige Tasten werden als abgelehnt gemeldet, einmal
        ax.queued_keys.iter_mut().for_each(|q| q.0 = Instant::now());
        ax.flush_due_keys();
        assert!(ax.queued_keys.is_empty() && ax.take_keys_error() && !ax.take_keys_error());
    }

    /// Ohne NLA kommt `OnConnected` schon vor der Anmeldemaske: "Verbunden" erst nach der Anmeldung.
    #[test]
    fn connected_only_after_login() {
        let (_g, mut app) = crate::testutil::demo_app("rdp-login", None);
        let c = app.conns.iter().find(|c| c.protocol == crate::model::Protocol::Rdp).cloned().unwrap();
        let mut ax = RdpAx::pending(app.build_spec(&c, None));
        let sink: IMsTscAxEvents = Sink { ev: ax.ev.clone() }.into();
        let raise = |id: i32| unsafe { sink.Invoke(id, &GUID::zeroed(), 0, DISPATCH_METHOD, &DISPPARAMS::default(), None, None, None) }.expect("Ereignis");
        raise(EV_CONNECTED);
        assert!(matches!(ax.poll(0), AxState::Connecting), "steht an der Anmeldemaske");
        raise(EV_LOGIN_COMPLETE);
        assert!(matches!(ax.poll(0), AxState::Connected));
        assert!(matches!(ax.poll(0), AxState::Running), "nur einmal gemeldet");

        // xrdp meldet die Anmeldung nie: nach der Wartezeit gilt die Sitzung als verbunden, und reißt
        // sie später ab, darf Reconnect wieder verbinden
        let mut ax = RdpAx::pending(app.build_spec(&c, None));
        ax.ev.borrow_mut().reached = Some(Instant::now());
        assert!(matches!(ax.poll(0), AxState::Connecting));
        assert!(ax.no_retry(), "endet an der Anmeldemaske");
        ax.ev.borrow_mut().reached = Instant::now().checked_sub(LOGIN_WAIT);
        assert!(matches!(ax.poll(0), AxState::Connected));
        assert!(!ax.no_retry());
    }

    /// Lage und Sichtbarkeit werden neu gesetzt, wenn sie sich ändern, und auch dann, wenn das
    /// Fenster anders sichtbar ist als zuletzt gesetzt (etwa weil das Steuerelement sich beim
    /// Verbinden selbst gezeigt hat): sonst bliebe es über einem offenen Menü.
    #[test]
    fn place_follows_real_visibility() {
        let r = (0, 0, 800, 600);
        assert!(needs_place(None, (r.0, r.1, r.2, r.3, true), false), "erstes Setzen");
        assert!(!needs_place(Some((0, 0, 800, 600, true)), (0, 0, 800, 600, true), true), "unverändert");
        assert!(needs_place(Some((0, 0, 800, 600, true)), (0, 0, 640, 600, true), true), "neue Größe");
        assert!(needs_place(Some((0, 0, 800, 600, true)), (0, 0, 800, 600, false), true), "verstecken");
        assert!(needs_place(Some((0, 0, 800, 600, false)), (0, 0, 800, 600, false), true), "versteckt gemerkt, aber sichtbar");
        assert!(needs_place(Some((0, 0, 800, 600, true)), (0, 0, 800, 600, true), false), "sichtbar gemerkt, aber versteckt");
    }

    #[test]
    fn holes_relative_to_control() {
        // Steuerelement bei (100, 50), 800x600; Flächen in Koordinaten des Hauptfensters
        let r = (100, 50, 800, 600);
        assert_eq!(holes_in(r, &[(80, 40, 60, 100)]), vec![(0, 0, 40, 90)], "nur der überlappende Teil, relativ");
        assert_eq!(holes_in(r, &[(0, 0, 50, 50)]), Vec::<(i32, i32, i32, i32)>::new(), "daneben: nichts");
        assert_eq!(holes_in(r, &[(850, 600, 100, 100)]), vec![(750, 550, 50, 50)], "rechts unten abgeschnitten");
        assert_eq!(holes_in(r, &[]), Vec::<(i32, i32, i32, i32)>::new());
    }

    #[test]
    fn desktop_size_per_display() {
        let win = (1000, 700);
        let mut s = RdpSettings { display: RdpDisplay::Window, resolution: "1280x1024".into(), ..Default::default() };
        assert_eq!(desktop_size(&s, win), (1280, 1024), "Fenster mit fester Auflösung");
        s.resolution = "murks".into();
        assert_eq!(desktop_size(&s, win), win, "Fenster, ungültige Auflösung: Innenfläche");
        s.display = RdpDisplay::Tab;
        assert_eq!(desktop_size(&s, win), win, "Tab: Tabfläche");
        s.display = RdpDisplay::TabKeepResolution;
        assert_eq!(desktop_size(&s, win), (800, 600), "feste Auflösung, ungültig");
        s.resolution = "1280x1024".into();
        assert_eq!(desktop_size(&s, win), (1280, 1024), "feste Auflösung");
        // Vollbild: das Fenster liegt schon randlos über dem Monitor, also die Innenfläche
        s.display = RdpDisplay::Fullscreen;
        assert_eq!(desktop_size(&s, (3840, 1600)), (3840, 1600));
    }

    /// Zurück ins Vollbild auf einem anderen Monitor: bei Art "Vollbild" bekommt die Gegenstelle
    /// dessen Größe, sonst nicht (dynamische Auflösung folgt ohnehin, feste bleibt).
    #[test]
    fn fullscreen_resize_per_monitor() {
        let mut s = RdpSettings { display: RdpDisplay::Fullscreen, ..Default::default() };
        let d = |w, h, p| Desk { size: (w, h), scale: (p, 100) };
        assert!(fullscreen_resize(&s, d(3840, 1600, 100), d(2560, 1440, 100)));
        assert!(fullscreen_resize(&s, d(2560, 1440, 100), d(2560, 1440, 150)), "gleiche Größe, andere Skalierung");
        assert!(!fullscreen_resize(&s, d(2560, 1440, 150), d(2560, 1440, 150)), "nichts anders");
        assert!(!fullscreen_resize(&s, d(2560, 1440, 100), d(0, 0, 100)), "kein Monitor");
        for kind in [RdpDisplay::Tab, RdpDisplay::TabKeepResolution, RdpDisplay::Window] {
            s.display = kind;
            assert!(!fullscreen_resize(&s, d(3840, 1600, 100), d(2560, 1440, 100)), "{kind:?}");
        }
        assert_eq!((session_scale(false, 144), session_scale(true, 144)), ((100, 100), (150, 140)));
    }

    /// Echtes Steuerelement (ohne Verbindung): nimmt es die Skalierungen an, die wir schicken?
    /// Von Hand: `cargo test --bin Remoteject scale_accepted -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn scale_accepted_by_control() {
        unsafe {
            let _ = OleInitialize(None);
        }
        let w = crate::rdp_window::RdpWindow::create("Test", (640, 480), 0, false, false).expect("Fenster");
        let (h, unk) = create_control(w.hwnd(), 640, 480).expect("Steuerelement");
        let set = |name: &str, v: Val| unsafe {
            let mut var = make(&v);
            let n = BSTR::from(name);
            let ok = vcall(&unk, &IID_EXTENDED, SLOT_EXT_PUT_PROPERTY, |f, this| {
                let f: extern "system" fn(*mut c_void, *const u16, *const VARIANT) -> HRESULT = std::mem::transmute(f);
                f(this, n.as_ptr(), &var)
            });
            let _ = VariantClear(&mut var);
            ok
        };
        for dpi in [96, 120, 144, 168, 192, 240, 288] {
            let (desk, dev) = crate::proto_rdp::scale_factors(dpi);
            assert!(set("DesktopScaleFactor", Val::U(desk)), "Desktop {desk}");
            assert!(set("DeviceScaleFactor", Val::U(dev)), "Gerät {dev}");
        }
        assert!(!set("DesktopScaleFactor", Val::I(150)), "Gegenprobe: mit Vorzeichen (VT_I4) abgelehnt");
        let disp = client_dispatch(&unk).expect("Schnittstelle");
        assert!(call(&disp, "GetErrorDescription", &[Val::U(2055), Val::I(0)]).is_ok());
        drop(unk);
        crate::winutil::destroy_window(h);
    }

    /// Automatisches Reconnect wartet auf einen Server, der nicht antwortet. Antwortet er oder lehnt er
    /// die Anmeldung ab, ist Schluss: sonst sperrte ein falsches Kennwort das Konto.
    #[test]
    fn retry_only_while_unreachable() {
        let (_g, mut app) = crate::testutil::demo_app("rdp-retry", None);
        let c = app.conns.iter().find(|c| c.protocol == crate::model::Protocol::Rdp).cloned().unwrap();
        let spec = app.build_spec(&c, None);
        app.sessions.shutdown();
        for (reached, logged_in, reason, stop) in [
            (false, false, 516, false),
            (false, false, 264, false),
            (false, false, 2055, true),
            (false, false, 3335, true),
            (true, false, 2308, true),
            (true, true, 2308, false),
        ] {
            let ax = RdpAx::pending(spec.clone());
            {
                let mut ev = ax.ev.borrow_mut();
                (ev.reached, ev.logged_in, ev.disconnected) = (reached.then(Instant::now), logged_in, Some(reason));
            }
            assert_eq!(ax.no_retry(), stop, "{reached} {logged_in} {reason}");
        }
    }

    /// Tastaturlayout beim Server: das echte Steuerelement verbindet sich mit einem Gegenüber auf
    /// 127.0.0.1, das nur den Verbindungsaufbau mitliest (ohne TLS, dann bricht es ab). Auf Zuruf
    /// wie `scale_accepted_by_control`.
    #[test]
    #[ignore]
    fn keyboard_layout_reaches_the_server() {
        use std::io::{Read, Write};
        use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
        unsafe {
            let _ = OleInitialize(None);
        }
        let layout_sent = |layout: &str| -> u32 {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let packet = |s: &mut std::net::TcpStream| {
                    let mut head = [0u8; 4];
                    s.read_exact(&mut head).unwrap();
                    let mut body = vec![0u8; u16::from_be_bytes([head[2], head[3]]) as usize - 4];
                    s.read_exact(&mut body).unwrap();
                    body
                };
                packet(&mut s);
                // X.224 Connection Confirm ohne Aushandlung: Standard-RDP-Sicherheit
                s.write_all(&[3, 0, 0, 11, 6, 0xd0, 0, 0, 0x12, 0x34, 0]).unwrap();
                let init = packet(&mut s);
                // CS_CORE (0xC001, Version 0x0008....): keyboardLayout ab Byte 16
                let at = init.windows(8).position(|w| w[..2] == [0x01, 0xc0] && w[6..] == [0x08, 0]).unwrap();
                let _ = tx.send(u32::from_le_bytes(init[at + 16..at + 20].try_into().unwrap()));
            });
            let (_g, mut app) = crate::testutil::demo_app("rdp-kbd", None);
            let c = app.conns.iter().find(|c| c.protocol == crate::model::Protocol::Rdp).cloned().unwrap();
            let mut spec = app.build_spec(&c, None);
            (spec.host, spec.username, spec.password, spec.domain) = ("127.0.0.1".into(), "test".into(), String::new(), String::new());
            let s = RdpSettings { port, disable_nla: true, keyboard_layout: layout.into(), ..Default::default() };
            spec.settings = ProtoSettings::Rdp(s.clone());
            app.sessions.shutdown();
            let w = crate::rdp_window::RdpWindow::create("Test", (640, 480), 0, false, false).expect("Fenster");
            let (h, unk) = create_control(w.hwnd(), 640, 480).expect("Steuerelement");
            let mut ax = RdpAx::pending(spec);
            (ax.disp, ax.unk, ax.hwnd) = (client_dispatch(&unk), Some(unk), h);
            ax.configure(&s, (640, 480)).unwrap();
            call(ax.disp.as_ref().unwrap(), "Connect", &[]).unwrap();
            let end = Instant::now() + Duration::from_secs(15);
            let got = loop {
                // SAFETY: übliche Nachrichtenschleife des eigenen Threads
                unsafe {
                    let mut msg: MSG = std::mem::zeroed();
                    while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                if let Ok(v) = rx.try_recv() {
                    break v;
                }
                assert!(Instant::now() < end, "kein Verbindungsaufbau");
                std::thread::sleep(Duration::from_millis(10));
            };
            ax.disconnect();
            got
        };
        assert_eq!(layout_sent("0000040c"), 0x40c);
        assert_eq!(layout_sent("00000411"), 0x411);
    }

    /// Meldung des Steuerelements zur Auflösung: Breite zuerst, die Argumente kommen rückwärts an.
    #[test]
    fn desktop_size_event() {
        let ev = Rc::new(RefCell::new(Events::default()));
        let sink: IMsTscAxEvents = Sink { ev: ev.clone() }.into();
        let mut args = [make(&Val::I(987)), make(&Val::I(1916))];
        let params = DISPPARAMS { rgvarg: args.as_mut_ptr(), rgdispidNamedArgs: std::ptr::null_mut(), cArgs: 2, cNamedArgs: 0 };
        unsafe { sink.Invoke(EV_DESKTOP_SIZE, &GUID::zeroed(), 0, DISPATCH_METHOD, &params, None, None, None) }.expect("Ereignis");
        assert_eq!(ev.borrow().desktop, Some((1916, 987)));
    }

    #[test]
    fn user_and_domain_split() {
        assert_eq!(split_user("CORP\\admin", ""), ("admin".into(), "CORP".into()));
        assert_eq!(split_user("admin", "CORP"), ("admin".into(), "CORP".into()));
        assert_eq!(split_user("admin@example.org", "X"), ("admin@example.org".into(), String::new()));
    }

    #[test]
    fn dynamic_wins_follows_the_path() {
        let mut s = RdpSettings { dynamic_resolution: true, ..Default::default() };
        for (d, wins) in [
            (RdpDisplay::Tab, true),
            (RdpDisplay::Window, true),
            (RdpDisplay::WindowMstsc, false),
            (RdpDisplay::TabKeepResolution, false),
            (RdpDisplay::Fullscreen, false),
            (RdpDisplay::FullscreenNative, true),
            (RdpDisplay::FullscreenAll, true),
            (RdpDisplay::FullscreenMulti, true),
        ] {
            s.display = d;
            assert_eq!(dynamic_wins(&s), wins, "{d:?}");
        }
        // Fenster über mstsc (USB-Umleitung): dort schreibt die .rdp-Datei keine dynamische Auflösung
        s.display = RdpDisplay::Window;
        s.usb_devices = true;
        assert!(!dynamic_wins(&s));
        s.dynamic_resolution = false;
        s.display = RdpDisplay::Tab;
        s.usb_devices = false;
        assert!(!dynamic_wins(&s));
    }

    #[test]
    fn dynamic_possible_ignores_the_flag() {
        // Ob der Haken wirken kann, hängt nur an Art und Weg, nicht am Haken selbst
        let mut s = RdpSettings { dynamic_resolution: false, ..Default::default() };
        for (d, possible) in [
            (RdpDisplay::Tab, true),
            (RdpDisplay::Window, true),
            (RdpDisplay::TabKeepResolution, false),
            (RdpDisplay::Fullscreen, false),
            (RdpDisplay::WindowMstsc, false),
            (RdpDisplay::FullscreenMulti, true),
        ] {
            s.display = d;
            assert_eq!(dynamic_possible(&s), possible, "{d:?}");
        }
        assert!(!s.dynamic_resolution, "der Haken bleibt unverändert");
    }

    #[test]
    fn variant_roundtrip() {
        let v = Owned(make(&Val::I(42)));
        assert_eq!(var_i32(&v), Some(42));
        let s = Owned(make(&Val::S("abc")));
        assert_eq!(var_string(&s).as_deref(), Some("abc"));
    }
}
