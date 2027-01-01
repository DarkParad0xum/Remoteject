//! Web-Verbindungen im Tab über WebView2 (Edge-Kern von Windows). Profil liegt portabel in
//! `data\WebView2`. Anmeldung: Formularfelder per Element-ID füllen (optional Enter)
//! oder HTTP-Basic über den Authorization-Header. Leere ElementIDs und die Platzhalter
//! [UserName]/[Password]/[OTP] heißen: das Feld auf der Seite selbst suchen. Den OTP-Code holt das
//! Skript erst, wenn ein OTP-Feld auftaucht (IPC "otp"), damit er auch auf einer zweiten Seite gilt. "Zertifikatsfehler ignorieren" antwortet auf
//! ServerCertificateErrorDetected mit "erlauben", nur für die Ansicht mit gesetztem Haken und nur
//! für die Hosts der Verbindung.

use crate::i18n::{t, tf};
use crate::session::LaunchSpec;
use crate::winutil::Hwnd;
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use wry::{dpi, Rect, WebContext, WebView, WebViewBuilder};

struct Parent(Hwnd);

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let nz = std::num::NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(nz));
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

/// Zertifikatsfehler dieser Ansicht durchwinken (WebView2 ab Runtime 1.0.1245, ICoreWebView2_14).
/// `hosts`: nur auf diesen, auf anderen warnt der Browser wie sonst; `None` = überall.
fn allow_certificate_errors(view: &WebView, hosts: Option<Vec<String>>) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2_14, COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW};
    use webview2_com::{take_pwstr, ServerCertificateErrorDetectedEventHandler};
    use windows_core_061::{Interface, PWSTR};
    use wry::WebViewExtWindows;
    let wv: ICoreWebView2_14 = view.webview().cast().map_err(|e| tf("Runtime zu alt ({})", "runtime too old ({})", &[&e.to_string()]))?;
    let handler = ServerCertificateErrorDetectedEventHandler::create(Box::new(move |_sender, args| {
        let Some(args) = args else { return Ok(()) };
        // SAFETY: args lebt für die Dauer des Aufrufs, WebView2 ruft im UI-Thread; die Adresse
        // gibt `take_pwstr` frei
        unsafe {
            if let Some(hosts) = &hosts {
                let mut uri = PWSTR::null();
                args.RequestUri(&mut uri)?;
                if !hosts.contains(&ascii_host(&take_pwstr(uri))) {
                    return Ok(());
                }
            }
            args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW)?;
        }
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: wv ist die lebende Ansicht, der Handler wird von WebView2 referenzgezählt gehalten
    unsafe { wv.add_ServerCertificateErrorDetected(&handler, &mut token) }.map_err(|e| e.to_string())
}

/// Wie lange dieselbe Adresse nicht noch einmal eine Antwort bekommt: fragt sie wieder, stimmen die Anmeldedaten nicht. Dann zeigt
/// WebView2 sein eigenes Anmeldefenster, statt das Konto in einer Schleife zu sperren.
const BASIC_AGAIN: std::time::Duration = std::time::Duration::from_secs(60);

/// Beantwortet die Basic-Anmeldung nur auf den Hosts der Verbindung (`tls`: nur über https). Als Kopfzeile mitgeschickt ginge sie bei
/// einer Umleitung an jeden fremden Rechner.
fn answer_basic_auth(view: &WebView, hosts: Vec<String>, tls: bool, (user, pass): (String, String)) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_10;
    use webview2_com::{take_pwstr, BasicAuthenticationRequestedEventHandler};
    use windows_core_061::{Interface, HSTRING, PWSTR};
    use wry::WebViewExtWindows;
    let wv: ICoreWebView2_10 = view.webview().cast().map_err(|e| tf("Runtime zu alt ({})", "runtime too old ({})", &[&e.to_string()]))?;
    let (user, pass) = (HSTRING::from(user), HSTRING::from(pass));
    let mut answered: std::collections::HashMap<String, std::time::Instant> = Default::default();
    let handler = BasicAuthenticationRequestedEventHandler::create(Box::new(move |_sender, args| {
        let Some(args) = args else { return Ok(()) };
        // SAFETY: args lebt für die Dauer des Aufrufs, WebView2 ruft im UI-Thread; die Adresse gibt `take_pwstr` frei
        unsafe {
            let mut uri = PWSTR::null();
            args.Uri(&mut uri)?;
            let uri = take_pwstr(uri);
            answered.retain(|_, t| t.elapsed() < BASIC_AGAIN);
            if basic_allowed(&hosts, tls, &uri) && !answered.contains_key(&uri) {
                let r = args.Response()?;
                r.SetUserName(&user)?;
                r.SetPassword(&pass)?;
                answered.insert(uri, std::time::Instant::now());
            }
        }
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: wv ist die lebende Ansicht, der Handler wird von WebView2 referenzgezählt gehalten
    unsafe { wv.add_BasicAuthenticationRequested(&handler, &mut token) }.map_err(|e| e.to_string())
}

fn basic_allowed(hosts: &[String], tls: bool, uri: &str) -> bool {
    let host = ascii_host(uri);
    !host.is_empty() && hosts.contains(&host) && (!tls || is_https(uri))
}

/// Gemerkte Zertifikatsausnahmen vergessen: WebView2 behält sie sonst bis zum Programmende, auch
/// für Ansichten ohne den Haken. Andere offene Ansichten mit Haken erlauben von selbst neu.
fn forget_certificate_errors(view: &WebView) {
    use webview2_com::ClearServerCertificateErrorActionsCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_14;
    use windows_core_061::Interface;
    use wry::WebViewExtWindows;
    if let Ok(wv) = view.webview().cast::<ICoreWebView2_14>() {
        let done = ClearServerCertificateErrorActionsCompletedHandler::create(Box::new(|_| Ok(())));
        // SAFETY: wv ist die lebende Ansicht, der Handler wird referenzgezählt gehalten
        let _ = unsafe { wv.ClearServerCertificateErrorActions(&done) };
    }
}

/// Weckt die Oberfläche, wenn eine WebView etwas will (Popup, OTP-Code): ohne Eingabe gibt es
/// sonst kein nächstes Bild, und erst dort wird die Warteschlange abgearbeitet.
pub static WAKE: std::sync::OnceLock<egui::Context> = std::sync::OnceLock::new();

pub(crate) fn wake() {
    if let Some(c) = WAKE.get() {
        c.request_repaint();
    }
}

/// Neue Tabs, die eine Seite öffnen will: (URL, mit Adressleiste wie der Tab der Seite?)
pub static POPUPS: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());

/// Eine WebView2-Ansicht im Hauptfenster: Platz, Sichtbarkeit, Löcher für Menüs, Eingabesperre und
/// Fokus. Gemeinsam für Webseiten (`WebTab`) und den eingebauten VNC-Viewer (`vnc::VncTab`).
pub struct Pane {
    view: Option<WebView>,
    _ctx: Option<WebContext>,
    last: Option<(i32, i32, i32, i32, bool)>,
    /// Ausgeschnittene Flächen (`set_holes`), relativ zur Ansicht
    holes: Vec<(i32, i32, i32, i32)>,
    /// Nimmt Eingaben an (`set_input`); während eines Dialogs nicht
    input: bool,
}

impl Default for Pane {
    /// Noch ohne Ansicht
    fn default() -> Self {
        Pane { view: None, _ctx: None, last: None, holes: Vec::new(), input: true }
    }
}

impl Pane {
    fn new(view: WebView, ctx: WebContext) -> Self {
        Pane { view: Some(view), _ctx: Some(ctx), ..Default::default() }
    }

    /// Unsichtbare Ansicht für eine eigene Seite des Programms unter `url` (Brücke auf 127.0.0.1):
    /// inkognito, ohne Entwicklertools, Popups, Downloads, Browser-Tasten und Kontextmenü, und sie
    /// kommt von `url` nicht weg. `on_msg` bekommt, was die Seite über `window.ipc` schickt.
    pub fn local_page(host: Hwnd, url: &str, on_msg: impl Fn(String) + 'static) -> Result<Self, String> {
        use wry::WebViewBuilderExtWindows;
        let mut ctx = WebContext::new(Some(crate::winutil::data_dir().join("WebView2")));
        let (own, from) = (url.to_string(), url.to_string());
        let view = WebViewBuilder::new_with_web_context(&mut ctx)
            .with_incognito(true)
            .with_devtools(false)
            .with_visible(false)
            .with_focused(false)
            .with_hotkeys_zoom(false)
            .with_browser_accelerator_keys(false)
            .with_default_context_menus(false)
            .with_bounds(Rect { position: dpi::LogicalPosition::new(0, 0).into(), size: dpi::LogicalSize::new(10, 10).into() })
            .with_navigation_handler(move |to| to == own)
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_ipc_handler(move |req| {
                if req.uri().to_string() == from {
                    on_msg(req.into_body());
                }
            })
            .with_url(url)
            .build_as_child(&Parent(host))
            .map_err(|e| format!("WebView2: {e}"))?;
        let _ = physical_pixels(&view);
        Ok(Pane::new(view, ctx))
    }

    pub fn exists(&self) -> bool {
        self.view.is_some()
    }

    /// Adresse, die die Ansicht gerade zeigt
    pub fn url(&self) -> Option<String> {
        self.view.as_ref().and_then(|v| v.url().ok())
    }

    /// Die Ansicht selbst, für Aufrufe, die wry nicht kennt
    fn core(&self) -> Option<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2> {
        use wry::WebViewExtWindows;
        self.view.as_ref().map(|v| v.webview())
    }

    pub fn script(&self, js: &str) {
        if let Some(v) = &self.view {
            let _ = v.evaluate_script(js);
        }
    }

    /// Wie `RdpAx::set_holes`: Flächen offener Menüs aus dem Trägerfenster der Ansicht (das wry
    /// anlegt, Elternfenster des WebView2-Controllers) ausschneiden. Nur bei Änderung.
    pub fn set_holes(&mut self, holes: Vec<(i32, i32, i32, i32)>) {
        if holes == self.holes {
            return;
        }
        let Some(hwnd) = self.container() else { return };
        let (w, h) = self.last.map(|l| (l.2, l.3)).unwrap_or((1, 1));
        crate::winutil::set_holes(hwnd, w, h, &holes);
        self.holes = holes;
    }

    /// Wie `RdpAx::set_input`, über das Trägerfenster der Ansicht.
    pub fn set_input(&mut self, on: bool) {
        if on == self.input {
            return;
        }
        let Some(hwnd) = self.container() else { return };
        crate::winutil::enable(hwnd, on);
        self.input = on;
    }

    /// Trägerfenster der Ansicht: wry legt es an, es ist das Elternfenster des WebView2-Controllers.
    pub fn container(&self) -> Option<crate::winutil::Hwnd> {
        use wry::WebViewExtWindows;
        let v = self.view.as_ref()?;
        let mut parent = Default::default();
        // SAFETY: der Controller lebt mit der Ansicht, ParentWindow schreibt nur das Handle
        unsafe { v.controller().ParentWindow(&mut parent) }.ok()?;
        Some(parent.0 as crate::winutil::Hwnd)
    }

    /// Position in physischen Pixeln relativ zum Client-Bereich des Hauptfensters.
    pub fn place(&mut self, r: (i32, i32, i32, i32), visible: bool) {
        let Some(v) = &self.view else { return };
        let key = (r.0, r.1, r.2, r.3, visible);
        if self.last == Some(key) {
            return;
        }
        self.last = Some(key);
        let _ = v.set_bounds(Rect { position: dpi::PhysicalPosition::new(r.0, r.1).into(), size: dpi::PhysicalSize::new(r.2.max(1) as u32, r.3.max(1) as u32).into() });
        let _ = v.set_visible(visible);
    }

    pub fn focus(&self) {
        if let Some(v) = &self.view {
            let _ = v.focus();
        }
    }
}

/// Ein CSS-Pixel ist ein Bildschirmpixel, auch bei 150 %: sonst skaliert WebView2 ein fremdes Bild
/// unscharf hoch und die Größe für den Server stimmt nicht.
fn physical_pixels(view: &WebView) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller3;
    use windows_core_061::Interface;
    use wry::WebViewExtWindows;
    let c: ICoreWebView2Controller3 = view.controller().cast().map_err(|e| e.to_string())?;
    // SAFETY: der Controller gehört zur lebenden Ansicht, einfache Einstellungen im UI-Thread
    unsafe {
        c.SetShouldDetectMonitorScaleChanges(false).map_err(|e| e.to_string())?;
        c.SetRasterizationScale(1.0).map_err(|e| e.to_string())
    }
}

pub struct WebTab {
    pub url: String,
    pub pane: Pane,
    same_tab: Arc<Mutex<Vec<String>>>,
    /// Offene OTP-Anfragen der Seite
    otp_requests: Arc<Mutex<u32>>,
    /// Hosts, deren Seite einen OTP-Code bekommt: die zum automatischen Einfüllen und jeder, auf
    /// dem "BN & KW setzen" benutzt wurde. Mit `true` nur über https
    otp_hosts: Arc<Mutex<Vec<(String, bool)>>>,
    /// "Cache löschen nach dem Schließen"
    clear_on_close: bool,
    /// "Zertifikatsfehler ignorieren"
    cert_errors: bool,
    /// Letzte Rückmeldung des Skripts zum Einfüllen, noch nicht abgeholt
    note: Arc<Mutex<Option<FillNote>>>,
    /// Zuletzt abgeholte, und ob in dieser Sitzung schon etwas eingefüllt wurde
    last_note: Option<FillNote>,
    filled: bool,
    /// Adressleiste sichtbar; eine Seite, die einen neuen Tab öffnet, gibt es ihm mit
    bar: Arc<AtomicBool>,
    /// Was in der Adressleiste gerade getippt wird, `None`: sie zeigt die Adresse der Seite
    pub typed: Option<String>,
    /// Die Seite hat seit dem letzten Bild die Tasten bekommen
    got_focus: Arc<AtomicBool>,
}

/// Was aus dem Einfüllen der Anmeldedaten wurde (IPC "fill:..." aus `login_script`).
#[derive(Clone, Debug, PartialEq)]
pub enum FillNote {
    Filled { user: bool, pass: bool, otp: bool },
    /// Kein Feld gefunden; `asked`: der Benutzer hat das Einfüllen selbst ausgelöst
    NotFound { asked: bool },
    /// Anmeldeformular auf einem Host, für den die Anmeldedaten nicht gelten
    OtherHost(String),
    /// Verbindung mit https, das Formular steht aber auf einer Seite ohne
    Plain(String),
}

impl FillNote {
    /// Jede Seite der Ansicht kann das schicken, deshalb nur feste Wörter; den Host nennt WebView2.
    fn parse(msg: &str, host: &str) -> Option<FillNote> {
        let what = msg.strip_prefix("fill:")?;
        let (what, asked) = what.strip_suffix('!').map_or((what, false), |w| (w, true));
        match what {
            "none" => Some(FillNote::NotFound { asked }),
            "host" if !host.is_empty() => Some(FillNote::OtherHost(host.into())),
            "plain" if !host.is_empty() => Some(FillNote::Plain(host.into())),
            "u" | "p" | "up" | "o" => Some(FillNote::Filled { user: what.contains('u'), pass: what.contains('p'), otp: what == "o" }),
            _ => None,
        }
    }

    /// Text für die Statuszeile, `true`: es wurde nichts eingefüllt, obwohl es sollte.
    pub fn message(&self) -> (bool, String) {
        match self {
            FillNote::Filled { otp: true, .. } => (false, t("OTP-Code eingefüllt.", "OTP code filled in.").into()),
            FillNote::Filled { user: true, pass: true, .. } => (false, t("Benutzer und Kennwort eingefüllt.", "User and password filled in.").into()),
            FillNote::Filled { user: true, .. } => (false, t("Benutzer eingefüllt.", "User filled in.").into()),
            FillNote::Filled { .. } => (false, t("Kennwort eingefüllt.", "Password filled in.").into()),
            FillNote::NotFound { asked: true } => (true, t("Auf der Seite ist kein Anmeldefeld zu finden. Die Felder lassen sich in den Anmeldedaten unter \"Erweitert\" festlegen.", "No sign-in field was found on the page. The fields can be set in the credentials under \"Advanced\".").into()),
            FillNote::NotFound { .. } => (false, t("Nichts eingefüllt, die Seite zeigt kein Anmeldefeld (vielleicht schon angemeldet).", "Nothing filled in, the page shows no sign-in field (perhaps already signed in).").into()),
            FillNote::OtherHost(h) => (true, tf("Nichts eingefüllt: das Anmeldeformular steht auf {}, dafür gelten die Anmeldedaten nicht. Gehört der Host dazu, ihn in den Anmeldedaten unter \"Erweitert\" eintragen.", "Nothing filled in: the sign-in form is on {}, the credentials do not apply there. If the host belongs to it, enter it in the credentials under \"Advanced\".", &[h])),
            FillNote::Plain(h) => (true, tf("Nichts eingefüllt: {} ist hier ohne https geöffnet.", "Nothing filled in: {} is open here without https.", &[h])),
        }
    }
}

impl WebTab {
    pub fn pending(url: String, bar: bool) -> Self {
        WebTab { bar: Arc::new(AtomicBool::new(bar)), typed: None, got_focus: Arc::default(), note: Arc::default(), last_note: None, filled: false, url, pane: Pane::default(), same_tab: Arc::new(Mutex::new(Vec::new())), otp_requests: Arc::new(Mutex::new(0)), otp_hosts: Arc::default(), clear_on_close: false, cert_errors: false }
    }

    /// Erzeugt die WebView beim ersten Aufruf. `Ok(true)` = gerade erzeugt.
    pub fn ensure(&mut self, host: Hwnd, spec: &LaunchSpec) -> Result<bool, String> {
        if let Some(v) = &self.pane.view {
            let pending: Vec<String> = self.same_tab.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default();
            for u in pending {
                let _ = v.load_url(&u);
            }
            let asked = self.otp_requests.lock().map(|mut n| std::mem::take(&mut *n)).unwrap_or(0);
            // Die Seite kann seit der Anfrage gewechselt haben, der Code geht an die gerade offene
            let here = v.url().is_ok_and(|u| may_have_otp(&self.otp_hosts, &u));
            if asked > 0 && here {
                match crate::otp::Totp::parse(&spec.cred_extra.otp_secret).map(|t| fresh_code(&t, t.now())) {
                    Ok(Ok(code)) => {
                        let _ = v.evaluate_script(&format!("window.__rdpmOtp&&window.__rdpmOtp({})", js_str(&code)));
                    }
                    // Läuft gleich ab: mit dem nächsten antworten
                    Ok(Err(wait)) => {
                        if let Ok(mut n) = self.otp_requests.lock() {
                            *n += asked;
                        }
                        if let Some(c) = WAKE.get() {
                            c.request_repaint_after(wait);
                        }
                    }
                    Err(_) => {}
                }
            }
            return Ok(false);
        }
        let mut ctx = WebContext::new(Some(crate::winutil::data_dir().join("WebView2")));
        let ws = match &spec.settings {
            crate::model::ProtoSettings::Web(w) => w.clone(),
            _ => Default::default(),
        };
        let popup_mode = ws.popup;
        let bar = self.bar.clone();
        self.clear_on_close = ws.clear_on_close && !ws.private_mode;
        self.cert_errors = ws.ignore_cert_errors;
        let mut builder = WebViewBuilder::new_with_web_context(&mut ctx);
        // Leser-Sperre: keine Entwicklertools (F12, Kontextmenü "Untersuchen"), dort stünde das
        // eingefüllte Kennwort im Klartext. Release-Fassungen haben sie ohnehin nicht (wry ohne
        // Feature devtools), das hier hält es auch für Debug-Fassungen und spätere Änderungen fest
        if !spec.may_reveal {
            builder = builder.with_devtools(false);
        }
        let mut builder = builder
            .with_incognito(ws.private_mode)
            .with_bounds(Rect { position: dpi::LogicalPosition::new(0, 0).into(), size: dpi::LogicalSize::new(10, 10).into() })
            // Popups wie WebView.axBrowser_NewWindow: 0 Normal (der Browser öffnet sein eigenes
            // Fenster), 1 blockieren, 2 eigenes Fenster der Anwendung, 3 neuer Tab
            .with_new_window_req_handler(move |url, _f| match popup_mode {
                1 => wry::NewWindowResponse::Deny,
                3 => {
                    if let Ok(mut q) = POPUPS.lock() {
                        q.push((url, bar.load(Ordering::Relaxed)));
                    }
                    wake();
                    wry::NewWindowResponse::Deny
                }
                _ => wry::NewWindowResponse::Allow,
            });
        let extra = &spec.cred_extra;
        let hosts = fill_hosts(&self.url, &extra.web_fill_hosts);
        let tls = is_https(&self.url);
        if let Ok(mut h) = self.otp_hosts.lock() {
            h.extend(hosts.iter().map(|x| (x.clone(), tls)));
        }
        let (otp_requests, otp_hosts, note) = (self.otp_requests.clone(), self.otp_hosts.clone(), self.note.clone());
        builder = builder.with_ipc_handler(move |req| {
            if let Some(n) = FillNote::parse(req.body(), &ascii_host(&req.uri().to_string())) {
                if let Ok(mut slot) = note.lock() {
                    *slot = Some(n);
                }
                wake();
                return;
            }
            // `window.ipc` hat jede Seite in der Ansicht, auch eine fremde nach einem Link
            if req.body() == "otp" && may_have_otp(&otp_hosts, &req.uri().to_string()) {
                if let Ok(mut n) = otp_requests.lock() {
                    *n += 1;
                }
                wake();
            }
        });
        // Mit Zertifikats-Handler erst laden, wenn er hängt, sonst kann die erste Seite davor fehlschlagen, bei Basic-Anmeldung ebenso
        let basic = extra.web_auth_mode == 1 && !spec.username.is_empty();
        if !ws.ignore_cert_errors && !basic {
            builder = builder.with_url(&self.url);
        }
        // Formular füllen bei "Unbekannt" und "Formular"
        if extra.web_auth_mode == 0 || extra.web_auth_mode == 2 {
            builder = builder.with_initialization_script(login_script(spec, Some((&hosts, tls))));
        }
        let view = builder.build_as_child(&Parent(host)).map_err(|e| format!("WebView2: {e}"))?;
        if ws.ignore_cert_errors {
            allow_certificate_errors(&view, Some(hosts.clone())).map_err(|e| format!("WebView2 ({}): {e}", t("Zertifikatsfehler ignorieren", "Ignore certificate errors")))?;
        }
        if basic {
            answer_basic_auth(&view, hosts, tls, spec.login()).map_err(|e| format!("WebView2 (Basic): {e}"))?;
        }
        // Ohne diese Meldungen hinkt nur die Adressleiste nach, die Seite geht trotzdem
        let _ = watch_address(&view, self.got_focus.clone());
        if ws.ignore_cert_errors || basic {
            let _ = view.load_url(&self.url);
        }
        self.pane = Pane::new(view, ctx);
        Ok(true)
    }

    /// "BN & KW setzen": Felder per Element-ID bzw. üblichen Namen füllen, auf jeder Seite der
    /// Ansicht. Für Leser nicht (Leser-Sperre), die Seite könnte zu einem fremden Host gehören.
    pub fn fill_login(&self, spec: &LaunchSpec) {
        if !spec.may_reveal {
            return;
        }
        if let (Some(u), Ok(mut h)) = (self.pane.url(), self.otp_hosts.lock()) {
            h.push((ascii_host(&u), false));
        }
        self.pane.script(&login_script(spec, None));
    }

    /// Neue Rückmeldung zum Einfüllen, jede nur einmal. "Kein Feld" nach dem Laden zählt nur, bis
    /// einmal etwas eingefüllt wurde: danach ist es die Seite hinter der Anmeldung.
    pub fn take_note(&mut self) -> Option<FillNote> {
        let n = self.note.lock().ok()?.take()?;
        let quiet = match &n {
            FillNote::Filled { .. } => {
                self.filled = true;
                false
            }
            FillNote::NotFound { asked } => !asked && self.filled,
            FillNote::OtherHost(_) | FillNote::Plain(_) => false,
        };
        let again = self.last_note.as_ref() == Some(&n) && !matches!(n, FillNote::Filled { .. } | FillNote::NotFound { asked: true });
        if quiet || again {
            return None;
        }
        self.last_note = Some(n.clone());
        Some(n)
    }

    /// Über WebView2 statt über die Seite: geht auch, wenn sie nicht geladen wurde
    pub fn reload(&self) {
        if let Some(v) = &self.pane.view {
            let _ = v.reload();
        }
    }

    pub fn bar_shown(&self) -> bool {
        self.bar.load(Ordering::Relaxed)
    }

    pub fn show_bar(&mut self, on: bool) {
        self.bar.store(on, Ordering::Relaxed);
        self.typed = None;
    }

    /// Adresse für die Adressleiste. Bevor die erste Seite lädt, die der Verbindung.
    pub fn address(&self) -> String {
        let now = self.pane.url().filter(|u| !u.is_empty() && u != "about:blank");
        without_login(now.as_deref().unwrap_or(&self.url))
    }

    /// Hat die Seite seit dem letzten Aufruf die Tasten bekommen?
    pub fn take_got_focus(&self) -> bool {
        self.got_focus.swap(false, Ordering::Relaxed)
    }

    /// Adresse aus der Adressleiste öffnen, nur im Tab: die Verbindung bleibt, wie sie ist.
    pub fn open(&self, typed: &str) -> Result<(), String> {
        let bad = || tf("Keine Webadresse (http oder https): {}", "Not a web address (http or https): {}", &[typed.trim()]);
        let url = typed_url(typed, &self.address()).ok_or_else(bad)?;
        let v = self.pane.view.as_ref().ok_or_else(|| t("Die Seite ist noch nicht bereit.", "The page is not ready yet.").to_string())?;
        v.load_url(&url).map_err(|_| bad())
    }

    /// Geht es zurück, geht es vor?
    pub fn history(&self) -> (bool, bool) {
        let Some(c) = self.pane.core() else { return (false, false) };
        let (mut back, mut forward) = Default::default();
        // SAFETY: die Ansicht lebt, beide Aufrufe schreiben nur den Wahrheitswert
        unsafe {
            let _ = c.CanGoBack(&mut back);
            let _ = c.CanGoForward(&mut forward);
        }
        (back.as_bool(), forward.as_bool())
    }

    pub fn go(&self, forward: bool) {
        if let Some(c) = self.pane.core() {
            // SAFETY: die Ansicht lebt; ohne Seite in dieser Richtung geschieht nichts
            let _ = unsafe { if forward { c.GoForward() } else { c.GoBack() } };
        }
    }
}

/// Weckt die Oberfläche, wenn sich Adresse oder Verlauf ändern, und merkt, wenn die Seite die Tasten bekommt.
fn watch_address(view: &WebView, got_focus: Arc<AtomicBool>) -> Result<(), String> {
    use webview2_com::{FocusChangedEventHandler, HistoryChangedEventHandler, SourceChangedEventHandler};
    use wry::WebViewExtWindows;
    let source = SourceChangedEventHandler::create(Box::new(|_, _| {
        wake();
        Ok(())
    }));
    let history = HistoryChangedEventHandler::create(Box::new(|_, _| {
        wake();
        Ok(())
    }));
    let focus = FocusChangedEventHandler::create(Box::new(move |_, _| {
        got_focus.store(true, Ordering::Relaxed);
        wake();
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: Ansicht und Controller leben, WebView2 hält die Handler referenzgezählt
    unsafe {
        view.webview().add_SourceChanged(&source, &mut token).map_err(|e| e.to_string())?;
        view.webview().add_HistoryChanged(&history, &mut token).map_err(|e| e.to_string())?;
        view.controller().add_GotFocus(&focus, &mut token).map_err(|e| e.to_string())
    }
}

/// Getippte Adresse als http- oder https-Adresse, sonst `None`. Andere Arten nie: mit "javascript:" läse
/// ein Leser das eingefüllte Kennwort aus der Seite, "file:" zeigte Dateien dieses PCs. Ohne Angabe gilt auf
/// demselben Host die Art der offenen Seite `current`, sonst http wie bei einer Verbindung.
fn typed_url(typed: &str, current: &str) -> Option<String> {
    let s = typed.trim();
    let scheme = s.split_once("://").map(|(x, _)| x).filter(|x| !x.contains(['/', '?', '#']));
    let url = match scheme {
        Some(_) => s.to_string(),
        None if s.parse::<std::net::Ipv6Addr>().is_ok() => format!("http://[{s}]"),
        None if is_https(current) && ascii_host(s) == ascii_host(current) => format!("https://{s}"),
        None => format!("http://{s}"),
    };
    let (_, rest) = url.split_once("://").filter(|_| crate::session::is_web_url(&url))?;
    let server = rest.split(['/', '?', '#']).next()?;
    let port = server.rsplit_once('@').map_or(server, |(_, h)| h);
    let port = port.rsplit_once(']').map_or(port, |(_, p)| p).split_once(':').map(|(_, p)| p);
    let port_ok = port.is_none_or(|p| p.is_empty() || p.parse::<u16>().is_ok());
    (port_ok && !host_of(&url).is_empty() && !server.contains(char::is_whitespace)).then_some(url)
}

/// Adresse ohne Anmeldung darin ("http://benutzer:kennwort@host/"), die gehört nicht auf den Bildschirm.
fn without_login(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.into() };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.into(),
    }
}

/// Bekommt die Seite `url` einen OTP-Code?
fn may_have_otp(hosts: &Mutex<Vec<(String, bool)>>, url: &str) -> bool {
    let host = ascii_host(url);
    !host.is_empty() && hosts.lock().is_ok_and(|h| h.iter().any(|(x, tls)| *x == host && (!tls || is_https(url))))
}

/// OTP-Code zum Einfüllen, aus `Totp::now`. Läuft er in den nächsten Sekunden ab, wäre er beim
/// Absenden schon alt: `Err` mit der Wartezeit bis zum nächsten.
fn fresh_code(totp: &crate::otp::Totp, (code, left): (String, u64)) -> Result<String, std::time::Duration> {
    if left <= (totp.period / 6).min(5) {
        return Err(std::time::Duration::from_secs(left));
    }
    Ok(code)
}

pub(crate) fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Formular füllen: Benutzer und Kennwort, sobald ein Kennwortfeld (oder die angegebenen IDs) da
/// ist, OTP, sobald ein OTP-Feld da ist. Läuft auf jeder Seite der Ansicht neu, so klappt auch ein
/// OTP-Schritt nach dem Absenden. Ohne Benutzer, Kennwort und Geheimnis bleibt alles unberührt.
/// `hosts`: nur auf diesen Hosts füllen (automatisch beim Laden: der der Verbindung und die
/// weiteren aus den Anmeldedaten, leer = nirgends), mit `true` nur über https; `None` = überall
/// ("BN & KW setzen", Schlüssel im Reiter).
/// Benutzer und Kennwort gelten je für sich: kommt das Kennwortfeld erst nach dem Absenden des
/// Benutzers auf derselben Seite, wird es dann gefüllt.
/// Abgesendet wird jeder Schritt höchstens einmal je Minute und dreimal je Stunde: kommt nach
/// einem falschen Kennwort wieder das Formular, sperrte eine Schleife sonst das Konto.
/// Hängt der Code an Kennwort oder Benutzername (`otp_mode`), fragt das Skript ihn erst beim
/// Füllen über IPC "otp" ab, damit er frisch ist, und füllt dann beide Felder zusammen.
/// Was daraus wurde, meldet es über IPC "fill:..." (`FillNote`), "!" am Ende: selbst ausgelöst.
fn login_script(spec: &LaunchSpec, hosts: Option<(&[String], bool)>) -> String {
    let e = &spec.cred_extra;
    let tls = hosts.is_some_and(|h| h.1);
    let hosts = hosts.map(|h| h.0);
    let has_otp = crate::otp::current_code(&e.otp_secret).is_some();
    format!(
        r#"(function(){{
  var C={{delay:{delay},hosts:{hosts},tls:{tls},fid:{fid},sid:{sid},uid:{uid},pid:{pid},oid:{oid},user:{user},pass:{pass},otp:{otp},mode:{mode},submit:{submit}}};
  if(!C.user && !C.pass && !C.otp) return;
  if(C.hosts && C.hosts.indexOf(location.hostname.replace(/^\[|\]$/g,'').toLowerCase())<0) return watch('host');
  if(C.tls && location.protocol!=='https:') return watch('plain');
  var doneU=false, doneP=false, doneO=false, asked=false, n=0, pend=null;
  function rep(k){{ if(window.ipc) window.ipc.postMessage('fill:'+k+(C.hosts?'':'!')); }}
  function watch(k){{ var m=0, w=setInterval(function(){{ if(Array.prototype.some.call(document.querySelectorAll('input[type=password]'),vis)){{ clearInterval(w); rep(k); }} else if(++m>60) clearInterval(w); }},250); }}
  function auto(id){{ return !id || /^\s*\[.*\]\s*$/.test(id); }}
  function vis(el){{ if(!el||el.disabled||el.readOnly||el.type==='hidden') return false; if(el.checkVisibility&&!el.checkVisibility({{checkOpacity:true,checkVisibilityCSS:true}})) return false; var r=el.getBoundingClientRect(); return r.width>0&&r.height>0; }}
  function byId(id){{ if(auto(id)) return null; var el=document.getElementById(id)||document.getElementsByName(id)[0]; if(!el){{ try{{ el=document.querySelector(id); }}catch(x){{}} }} return el||null; }}
  function form(){{ var f=byId(C.fid); if(!f) return null; return f.tagName==='FORM'?f:(f.form||f); }}
  function inputs(root,types){{ return Array.prototype.filter.call((root||form()||document).querySelectorAll('input'),function(el){{ return types.indexOf((el.type||'text').toLowerCase())>=0 && vis(el); }}); }}
  function isOtp(el){{ var s=((el.name||'')+' '+(el.id||'')+' '+(el.autocomplete||'')+' '+(el.placeholder||'')).toLowerCase(); return /one-time-code|otp|totp|2fa|mfa|token|passcode|verification|code|pin/.test(s); }}
  function findPass(){{ return byId(C.pid) || inputs(null,['password']).filter(function(el){{ return !isOtp(el); }})[0] || null; }}
  function findOtp(){{
    var el=byId(C.oid); if(el) return el;
    var all=inputs(null,['text','tel','number','password']);
    return all.filter(function(x){{ return (x.autocomplete||'').toLowerCase()==='one-time-code'; }})[0] || all.filter(function(x){{ return x.type!=='password' && isOtp(x); }})[0] || null;
  }}
  function findUser(p){{
    var el=byId(C.uid); if(el) return el;
    if(!p) return null;
    var c=inputs(p.form||null,['text','email','tel']).filter(function(x){{ return !isOtp(x) && (x.compareDocumentPosition(p)&4); }});
    return c.filter(function(x){{ return /username|email/.test((x.autocomplete||'').toLowerCase()) || /user|login|mail|account|benutzer|anmelde|txt_user/.test(((x.name||'')+' '+(x.id||'')).toLowerCase()); }})[0] || c[c.length-1] || null;
  }}
  function set(el,v){{ if(!el) return; el.focus(); var d=Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value'); if(d&&d.set) d.set.call(el,v); else el.value=v; el.dispatchEvent(new Event('input',{{bubbles:true}})); el.dispatchEvent(new Event('change',{{bubbles:true}})); }}
  function again(step){{ try{{ var k='__rdpm_sent_'+step, now=Date.now(), l=JSON.parse(sessionStorage.getItem(k)||'[]').filter(function(x){{ return now-x<3600000; }}); if(l.length>=3||(l.length&&now-l[l.length-1]<60000)) return false; l.push(now); sessionStorage.setItem(k,JSON.stringify(l)); return true; }}catch(x){{ return false; }} }}
  function send(t,step){{ if(!C.submit||!t||!again(step)) return; var b=byId(C.sid); if(b){{ b.click(); return; }} var f=t.form||(form()&&form().tagName==='FORM'?form():null); if(f){{ if(f.requestSubmit) f.requestSubmit(); else f.submit(); }} else {{ ['keydown','keypress','keyup'].forEach(function(k){{ t.dispatchEvent(new KeyboardEvent(k,{{key:'Enter',code:'Enter',keyCode:13,which:13,bubbles:true}})); }}); }} }}
  function joined(code){{ var u=C.user, p=C.pass; if(C.mode===1) p=p+code; else if(C.mode===2) p=code+p; else if(C.mode===3) u=u+code; else if(C.mode===4) u=code+u; return [u,p]; }}
  window.__rdpmOtp=function(code){{
    if(C.mode>0){{ if(!pend) return; var v=joined(code), x=pend; pend=null; put(x.p,x.u,v[0],v[1]); doneO=true; send(x.p||x.u,x.p?'p':'u'); return; }}
    var o=findOtp(); if(doneO) return; if(!o){{ asked=false; return; }} set(o,code); doneO=true; rep('o'); send(o,'o');
  }};
  function put(p,u,user,pass){{ if(u&&user){{ set(u,user); doneU=true; n=0; }} if(p&&pass){{ set(p,pass); doneU=doneP=true; }} var k=(u&&user?'u':'')+(p&&pass?'p':''); if(k) rep(k); }}
  function fill(){{
    var o=C.otp&&C.mode===0&&!doneO?findOtp():null;
    if(!doneP){{
      var p=findPass(), u=doneU?null:findUser(p);
      if(o&&p===o) p=null;
      if(p&&!vis(p)&&(doneU||(u&&vis(u)))) p=null;
      if(C.otp&&!doneO&&(C.mode>2?u&&C.user:C.mode>0&&p&&C.pass)){{
        pend={{p:p,u:u}};
        if(!asked&&window.ipc){{ asked=true; window.ipc.postMessage('otp'); }}
        return false;
      }}
      if((p&&C.pass)||(u&&C.user)){{
        put(p,u,C.user,C.pass);
        if(!o) send(p||u,p?'p':'u');
      }}
    }}
    if(o&&!asked&&window.ipc){{ asked=true; window.ipc.postMessage('otp'); }}
    return (doneU||!C.user)&&(doneP||!C.pass)&&(doneO||!C.otp);
  }}
  function go(){{
    document.addEventListener('DOMContentLoaded',fill);
    var iv=setInterval(function(){{ if(fill()) clearInterval(iv); else if(++n>60){{ clearInterval(iv); if(!doneU&&!doneP&&!doneO) rep('none'); }} }},250);
  }}
  if(C.delay>0) setTimeout(go,C.delay); else go();
}})();"#,
        hosts = serde_json::to_string(&hosts).unwrap_or_else(|_| "[]".into()),
        tls = tls,
        delay = e.web_fill_delay_ms.min(60_000),
        fid = js_str(&e.web_form_element),
        sid = js_str(&e.web_submit_element),
        uid = js_str(&e.web_user_element),
        pid = js_str(&e.web_pass_element),
        oid = js_str(&e.web_otp_element),
        user = js_str(&spec.username),
        pass = js_str(&spec.password),
        otp = if has_otp { "true" } else { "false" },
        mode = e.otp_mode,
        submit = if e.web_auto_submit { "true" } else { "false" }
    )
}

// ---- Formularfelder erkennen ----------------------------------------------------------

/// Ergebnis von "Formularfelder erkennen": ElementIDs (oder Namen) der gefundenen Felder, leer =
/// nicht gefunden oder ohne ID und Namen (dann sucht das Einfüllen selbst).
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct Detected {
    /// Host, auf dem das Formular stand (nach Weiterleitungen)
    pub host: String,
    /// Adresse, mit der die Erkennung lief
    #[serde(skip)]
    pub url: String,
    /// Felder gefunden, auch wenn keins eine ID oder einen Namen hat
    pub found: bool,
    pub form: String,
    pub user: String,
    pub pass: String,
    pub otp: String,
    pub submit: String,
}

pub enum DetectStatus {
    Running,
    Done(Result<Detected, String>),
}

/// Höchstens 30 s (Weiterleitungen, langsame Anmeldeseiten), dann gilt die Seite als ohne
/// Anmeldeformular.
const DETECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

struct Detector {
    key: String,
    url: String,
    view: Option<WebView>,
    _ctx: Option<WebContext>,
    reply: Arc<Mutex<Option<String>>>,
    /// Letztes Lebenszeichen der Seite (Host, Zahl der Eingabefelder) für die Fehlermeldung
    seen: Arc<Mutex<Option<String>>>,
    started: std::time::Instant,
    done: Option<Result<Detected, String>>,
}

thread_local! {
    /// Eine Erkennung zur Zeit; die WebView lebt im UI-Thread
    static DETECT: std::cell::RefCell<Option<Detector>> = const { std::cell::RefCell::new(None) };
}

/// Erkennung für `key` (Dialogfeld) starten; eine laufende andere wird verworfen. Die Ansicht
/// entsteht im nächsten `detect_tick`, wenn das Hauptfenster bekannt ist.
pub fn detect_start(key: &str, url: &str) {
    DETECT.with(|d| {
        *d.borrow_mut() = Some(Detector { key: key.into(), url: url.trim().into(), view: None, _ctx: None, reply: Arc::new(Mutex::new(None)), seen: Arc::new(Mutex::new(None)), started: std::time::Instant::now(), done: None });
    });
}

/// Läuft eine Erkennung, deren Ergebnis noch aussteht? (Foto wartet darauf)
pub fn detect_busy() -> bool {
    DETECT.with(|d| d.borrow().as_ref().is_some_and(|x| x.done.is_none()))
}

/// Läuft für `key` eine Erkennung, oder liegt ihr Ergebnis noch da? Anders als `detect_status`
/// bleibt es dabei liegen.
pub fn detect_pending(key: &str) -> bool {
    DETECT.with(|d| d.borrow().as_ref().is_some_and(|x| x.key == key))
}

/// Stand der Erkennung für `key`; ein fertiges Ergebnis wird dabei abgeholt (nur einmal).
pub fn detect_status(key: &str) -> Option<DetectStatus> {
    DETECT.with(|d| {
        let mut d = d.borrow_mut();
        let det = d.as_mut().filter(|x| x.key == key)?;
        match det.done.take() {
            Some(r) => {
                *d = None;
                Some(DetectStatus::Done(r))
            }
            None => Some(DetectStatus::Running),
        }
    })
}

/// Einmal je Frame: Ansicht anlegen, Antwort der Seite lesen, nach der Frist aufgeben.
pub fn detect_tick(host: Option<Hwnd>) {
    DETECT.with(|d| {
        let mut d = d.borrow_mut();
        let Some(det) = d.as_mut() else { return };
        if det.done.is_some() {
            return;
        }
        if let Some(json) = det.reply.lock().ok().and_then(|mut r| r.take()) {
            det.done = Some(parse_detected(&json).map(|d| Detected { url: det.url.clone(), ..d }));
            end_detection(det);
            wake();
            return;
        }
        if det.started.elapsed() > DETECT_TIMEOUT {
            let seen = det.seen.lock().ok().and_then(|s| s.clone());
            let parts: Vec<&str> = seen.as_deref().map(|s| s.split('|').collect()).unwrap_or_default();
            let msg = match parts.as_slice() {
                [host, n, all, ..] => crate::i18n::tf(
                    "Auf der Seite wurde kein Anmeldeformular gefunden ({}: {} sichtbare von {} Eingabefeldern).",
                    "No sign-in form was found on the page ({}: {} visible of {} input fields).",
                    &[host, n, all],
                ),
                _ => t("Die Seite hat nicht geantwortet (nicht erreichbar, Zertifikat oder blockiert).", "The page did not respond (unreachable, certificate or blocked).").to_string(),
            };
            det.done = Some(Err(msg));
            end_detection(det);
            wake();
            return;
        }
        if det.view.is_none() {
            let Some(h) = host else { return };
            if let Err(e) = detect_view(det, h) {
                det.done = Some(Err(e));
                wake();
            }
        }
    });
}

/// Ansicht schließen, ihre Zertifikatsausnahmen gelten danach nicht weiter.
fn end_detection(det: &mut Detector) {
    if let Some(v) = det.view.take() {
        forget_certificate_errors(&v);
    }
}

/// Unsichtbare Ansicht: privat (keine alte Anmeldung, die das Formular überspringt), außerhalb des
/// Fensters, damit sie rendert, ohne dass man sie sieht. Zertifikatsfehler werden durchgewinkt: sie
/// liest nur die Felder und schickt nichts ab.
fn detect_view(det: &mut Detector, host: Hwnd) -> Result<(), String> {
    let mut ctx = WebContext::new(Some(crate::winutil::data_dir().join("WebView2")));
    let reply = det.reply.clone();
    let seen = det.seen.clone();
    let view = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_incognito(true)
        .with_devtools(false)
        .with_bounds(Rect { position: dpi::LogicalPosition::new(-6000, -6000).into(), size: dpi::LogicalSize::new(1024, 768).into() })
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_initialization_script(DETECT_SCRIPT)
        .with_ipc_handler(move |req| {
            if let Some(json) = req.body().strip_prefix("detect:") {
                if let Ok(mut r) = reply.lock() {
                    *r = Some(json.to_string());
                }
                wake();
            } else if let Some(s) = req.body().strip_prefix("detect-seen:") {
                if let Ok(mut r) = seen.lock() {
                    *r = Some(s.chars().take(200).collect());
                }
            }
        })
        .build_as_child(&Parent(host))
        .map_err(|e| format!("WebView2: {e}"))?;
    let _ = allow_certificate_errors(&view, None);
    view.load_url(&det.url).map_err(|e| format!("WebView2: {e}"))?;
    det.view = Some(view);
    det._ctx = Some(ctx);
    Ok(())
}

/// Test: Antwort der Seite, als käme sie über IPC.
#[cfg(test)]
pub fn detect_reply_for_test(json: &str) {
    DETECT.with(|d| {
        if let Some(det) = d.borrow_mut().as_mut() {
            if let Ok(mut r) = det.reply.lock() {
                *r = Some(json.to_string());
            }
        }
    });
}

pub fn parse_detected(json: &str) -> Result<Detected, String> {
    let d: Detected = serde_json::from_str(json).map_err(|e| e.to_string())?;
    if !d.found && d.user.is_empty() && d.pass.is_empty() && d.otp.is_empty() && d.form.is_empty() {
        return Err(t("Auf der Seite wurde kein Anmeldeformular gefunden.", "No sign-in form was found on the page.").into());
    }
    Ok(d)
}

/// Sucht wie das Einfüllen (`login_script`) Kennwort-, Benutzer- und OTP-Feld, dazu Formular und
/// Anmeldeknopf, und meldet je Element die ID, sonst den Namen, sonst leer, dazu den Host. Wartet
/// auf ein Kennwortfeld; zeigt die Seite nach 3 s nur ein Benutzerfeld (Anmeldung in zwei
/// Schritten wie Sophos ID), zählt das auch. Versteckte Felder zählen nicht (Seiten, die erst die
/// Anmeldeart wählen lassen, etwa Sophos Firewall): dort würde sonst vor der Wahl eingefüllt. Gemessen wird nach der Uhr: eine unsichtbare Ansicht
/// bremst Zeitgeber, Takte zu zählen hieße warten, bis die Frist abläuft.
const DETECT_SCRIPT: &str = r#"(function(){
  if(window.top!==window) return;
  var t0=Date.now(), sent=false;
  function vis(el){ if(!el||el.disabled||el.type==='hidden') return false; if(el.checkVisibility&&!el.checkVisibility({checkOpacity:true,checkVisibilityCSS:true})) return false; var r=el.getBoundingClientRect(); return r.width>0&&r.height>0; }
  function inputs(root,types){ return Array.prototype.filter.call((root||document).querySelectorAll('input'),function(el){ return types.indexOf((el.type||'text').toLowerCase())>=0 && vis(el); }); }
  function isOtp(el){ var s=((el.name||'')+' '+(el.id||'')+' '+(el.autocomplete||'')+' '+(el.placeholder||'')).toLowerCase(); return /one-time-code|otp|totp|2fa|mfa|token|passcode|verification|code|pin/.test(s); }
  function ref(el){ if(!el) return ''; if(el.id && document.querySelectorAll('#'+CSS.escape(el.id)).length===1) return el.id; if(el.name && document.getElementsByName(el.name).length===1) return el.name; return ''; }
  function findUser(p,root){
    var c=inputs(root,['text','email','tel']).filter(function(x){ return !isOtp(x) && (!p || (x.compareDocumentPosition(p)&4)); });
    return c.filter(function(x){ return /username|email/.test((x.autocomplete||'').toLowerCase()) || /user|login|mail|account|benutzer|anmelde|txt_user/.test(((x.name||'')+' '+(x.id||'')).toLowerCase()); })[0] || c[c.length-1] || null;
  }
  function findSubmit(root){
    var b=(root||document).querySelectorAll('button,input[type=submit],input[type=button],input[type=image],a[role=button],[role=button]');
    var list=Array.prototype.filter.call(b,vis);
    return list.filter(function(x){ return (x.type||'').toLowerCase()==='submit'; })[0]
      || list.filter(function(x){ return /anmeld|einlog|login|log in|logon|sign in|signin|weiter|next|submit|ok/.test(((x.innerText||x.value||'')+' '+(x.id||'')+' '+(x.name||'')).toLowerCase()); })[0] || null;
  }
  function look(){
    if(sent) return;
    var p=inputs(null,['password']).filter(function(el){ return !isOtp(el); })[0]||null;
    var all=inputs(null,['text','tel','number','password']);
    var o=all.filter(function(x){ return (x.autocomplete||'').toLowerCase()==='one-time-code'; })[0] || all.filter(function(x){ return x.type!=='password' && isOtp(x); })[0] || null;
    var u=findUser(p, p&&p.form);
    if(!p && !(u && Date.now()-t0>3000) && !o) return;
    var f=(p&&p.form)||(u&&u.form)||(o&&o.form)||null;
    var s=findSubmit(f)||(f?null:findSubmit(null));
    sent=true;
    window.ipc.postMessage('detect:'+JSON.stringify({host:location.hostname.replace(/^\[|\]$/g,'').toLowerCase(),found:true,form:ref(f),user:ref(u),pass:ref(p),otp:ref(o),submit:ref(s)}));
  }
  var last=0;
  var iv=setInterval(function(){
    look();
    if(!sent && Date.now()-last>1000 && window.ipc){ last=Date.now(); window.ipc.postMessage('detect-seen:'+location.hostname+'|'+inputs(null,['text','email','tel','number','password']).length+'|'+document.querySelectorAll('input:not([type=hidden])').length); }
    if(sent||Date.now()-t0>28000) clearInterval(iv);
  },250);
})();"#;

// ---- Schließen mit "Cache löschen" ------------------------------------------------------

/// Geschlossene Ansichten, deren Daten noch gelöscht werden: (Ansicht, offene Aufrufe, Frist).
/// Die Ansicht muss leben, bis WebView2 fertig ist; sie ist dabei schon unsichtbar.
type Retiring = (WebTab, Arc<std::sync::atomic::AtomicUsize>, std::time::Instant);
thread_local! {
    static RETIRING: std::cell::RefCell<Vec<Retiring>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Tab geschlossen: ohne "Cache löschen" sofort weg, sonst erst Cache und Seitendaten löschen.
pub fn retire(w: WebTab) {
    if let Some(v) = w.pane.view.as_ref().filter(|_| w.cert_errors) {
        forget_certificate_errors(v);
    }
    let Some(v) = w.pane.view.as_ref().filter(|_| w.clear_on_close) else { return };
    let _ = v.set_visible(false);
    let mut origins = vec![origin_of(&w.url)];
    if let Ok(cur) = v.url() {
        let o = origin_of(&cur);
        if o.contains("://") && !origins.contains(&o) {
            origins.push(o);
        }
    }
    let pending = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // Cache ist nicht nach Seite getrennt: ganz leeren schadet nicht, andere Tabs laden nur neu.
    // Cookies und Speicher nur für die Seite dieser Verbindung, andere Tabs bleiben angemeldet.
    let mut calls = vec![("Network.clearBrowserCache", "{}".to_string())];
    for o in &origins {
        calls.push(("Storage.clearDataForOrigin", serde_json::json!({ "origin": o, "storageTypes": "all" }).to_string()));
    }
    for (method, params) in calls {
        pending.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if devtools_call(v, method, &params, pending.clone()).is_err() {
            pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    RETIRING.with(|r| r.borrow_mut().push((w, pending, deadline)));
}

/// Fertig gelöschte (oder zu lange wartende) Ansichten freigeben. Einmal je Bild.
pub fn reap() {
    let now = std::time::Instant::now();
    RETIRING.with(|r| r.borrow_mut().retain(|(_, n, until)| n.load(std::sync::atomic::Ordering::SeqCst) > 0 && now < *until));
}

/// Beim Beenden: Nachrichten verarbeiten, bis alle Löschaufträge fertig sind (höchstens `max`).
pub fn finish_retiring(max: std::time::Duration) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
    let end = std::time::Instant::now() + max;
    while RETIRING.with(|r| !r.borrow().is_empty()) && std::time::Instant::now() < end {
        // SAFETY: übliche Nachrichtenschleife des UI-Threads
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        reap();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    RETIRING.with(|r| r.borrow_mut().clear());
}

/// DevTools-Protokoll-Aufruf; `pending` zählt herunter, wenn WebView2 antwortet.
fn devtools_call(view: &WebView, method: &str, params: &str, pending: Arc<std::sync::atomic::AtomicUsize>) -> Result<(), String> {
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
    use windows_core_061::PCWSTR;
    use wry::WebViewExtWindows;
    let m: Vec<u16> = method.encode_utf16().chain(Some(0)).collect();
    let p: Vec<u16> = params.encode_utf16().chain(Some(0)).collect();
    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |_result, _json| {
        pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        wake();
        Ok(())
    }));
    // SAFETY: m und p sind nullterminiert und leben über den Aufruf hinaus (WebView2 kopiert sie)
    unsafe { view.webview().CallDevToolsProtocolMethod(PCWSTR(m.as_ptr()), PCWSTR(p.as_ptr()), &handler) }.map_err(|e| e.to_string())
}

/// Origin einer URL wie der Browser sie sieht: schema://host[:port], Standardport weggelassen.
fn origin_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let scheme = scheme.to_ascii_lowercase();
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let auth = auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(auth).to_ascii_lowercase();
    let auth = match (scheme.as_str(), auth.rsplit_once(':')) {
        ("http", Some((h, "80"))) | ("https", Some((h, "443"))) => h.to_string(),
        _ => auth,
    };
    format!("{scheme}://{auth}")
}

/// Hosts, auf denen beim Laden eingefüllt wird: der der Adresse und die weiteren aus
/// `web_fill_hosts` (Komma, Semikolon oder Leerzeichen getrennt, auch als URL), klein, ohne Doppelte.
pub fn fill_hosts(url: &str, extra: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for h in std::iter::once(url).chain(extra.split([',', ';', ' ', '\n'])).map(|s| ascii_host(s.trim())) {
        if !h.is_empty() && !out.contains(&h) {
            out.push(h);
        }
    }
    out
}

/// `host_of`, klein und wie der Browser ihn meldet: Umlaute als Punycode.
fn ascii_host(url: &str) -> String {
    let h = host_of(url);
    idna::domain_to_ascii(&h).unwrap_or_else(|_| h.to_ascii_lowercase())
}

fn is_https(url: &str) -> bool {
    url.trim().get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"))
}

/// Hostname einer URL ohne Schema, Anmeldung, Port und Pfad.
pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(auth);
    if let Some(v6) = host.strip_prefix('[') {
        return v6.split(']').next().unwrap_or("").to_string();
    }
    host.split(':').next().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn fill_hosts_lists() {
        assert_eq!(super::fill_hosts("https://central.example.com/manage", ""), vec!["central.example.com"]);
        assert_eq!(super::fill_hosts("https://Central.example.com", "login.example.com, https://LOGIN.example.com/x; id.example.com"), vec!["central.example.com", "login.example.com", "id.example.com"]);
    }

    /// Ein OTP-Code geht nur an Hosts der Verbindung, nie an eine Seite ohne Host
    #[test]
    fn otp_only_for_own_hosts() {
        let list = |tls| super::fill_hosts("https://portal.example.com/", "login.example.com").into_iter().map(|h| (h, tls)).collect();
        let hosts = std::sync::Mutex::new(list(true));
        assert!(super::may_have_otp(&hosts, "https://LOGIN.example.com/otp?x=1"));
        assert!(super::may_have_otp(&std::sync::Mutex::new(list(false)), "http://login.example.com/"), "Verbindung über http");
        for u in ["http://portal.example.com/", "https://fremd.example.com/", "https://portal.example.com.fremd.test/", "about:blank", "data:text/html,x", ""] {
            assert!(!super::may_have_otp(&hosts, u), "{u}");
        }
    }

    /// Basic-Anmeldung nur für die Hosts der Verbindung, nach https nie über http
    #[test]
    fn basic_only_for_own_hosts() {
        let hosts = super::fill_hosts("https://portal.example.com/", "login.example.com");
        assert!(super::basic_allowed(&hosts, true, "https://portal.example.com:8443/x") && super::basic_allowed(&hosts, true, "https://LOGIN.example.com/"));
        assert!(super::basic_allowed(&hosts, false, "http://portal.example.com/"));
        for u in ["http://portal.example.com/", "https://fremd.example.com/", "https://portal.example.com.fremd.test/", "https://portal.example.com@fremd.test/", ""] {
            assert!(!super::basic_allowed(&hosts, true, u), "{u}");
        }
    }

    /// Umlaute in der Adresse: der Browser meldet den Host als Punycode
    #[test]
    fn umlaut_hosts_match_the_browser() {
        assert_eq!(super::fill_hosts("https://Bücher.example/x", "https://xn--bcher-kva.example; [::1]"), vec!["xn--bcher-kva.example", "::1"]);
        assert_eq!(super::ascii_host("https://[FE80::1]:443/"), "fe80::1");
        assert_eq!(super::ascii_host("http://Mein_Switch:8080/"), "mein_switch");
    }

    /// Kein Code, der beim Absenden schon abgelaufen ist
    #[test]
    fn otp_code_about_to_expire_waits() {
        let t = crate::otp::Totp::parse("GEZDGNBVGY3TQOJQ").unwrap();
        assert_eq!(super::fresh_code(&t, ("123456".into(), 30)), Ok("123456".to_string()));
        assert_eq!(super::fresh_code(&t, ("123456".into(), 6)), Ok("123456".to_string()));
        assert_eq!(super::fresh_code(&t, ("123456".into(), 5)), Err(std::time::Duration::from_secs(5)));
    }

    #[test]
    fn host_of_urls() {
        assert_eq!(super::host_of("https://switch01.lan:8443/login?x=1"), "switch01.lan");
        assert_eq!(super::host_of("http://user:pw@10.0.0.5/"), "10.0.0.5");
        assert_eq!(super::host_of("intranet"), "intranet");
        assert_eq!(super::host_of("https://[fe80::1]:443/"), "fe80::1");
    }

    // Praxistest mit echter WebView2 gegen einen Server auf 127.0.0.1, nur auf Zuruf (Fenster neben
    // dem Bildschirm): `cargo test --bin Remoteject web::tests::live -- --ignored --test-threads=1`

    /// Lädt `/` mit den Einstellungen und liefert die Anfragen (erste Zeile und Authorization), bis
    /// `done` zufrieden ist.
    /// Rückmeldungen zum Einfüllen stehen als "note: ..." darunter.
    fn live(page: &'static str, extra: crate::model::CredentialExtra, done: impl Fn(&[String]) -> bool) -> Vec<String> {
        live_with(page, extra, |_, seen| done(seen))
    }

    /// Wie `live`, `done` bekommt dazu den Tab.
    fn live_with(page: &'static str, extra: crate::model::CredentialExtra, mut done: impl FnMut(&super::WebTab, &[String]) -> bool) -> Vec<String> {
        use std::io::{Read, Write};
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        let basic = extra.web_auth_mode == 1;
        std::thread::spawn(move || {
            for s in l.incoming() {
                let (mut s, tx) = (s.unwrap(), tx.clone());
                std::thread::spawn(move || {
                    let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
                    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut buf) {
                            Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                            _ => return,
                        }
                    }
                    let text = String::from_utf8_lossy(&got).into_owned();
                    let auth = text.lines().find(|l| l.to_ascii_lowercase().starts_with("authorization:")).unwrap_or("");
                    let _ = tx.send(format!("{} {auth}", text.lines().next().unwrap_or("")));
                    let status = if basic && auth.is_empty() { "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"" } else { "200 OK" };
                    let _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{page}", page.len()).as_bytes());
                });
            }
        });
        let (_g, app) = crate::testutil::demo_app("web-live", None);
        let c = app.conns.iter().find(|c| c.protocol == crate::model::Protocol::Rdp).cloned().unwrap();
        let mut spec = app.build_spec(&c, None);
        spec.settings = crate::model::ProtoSettings::Web(crate::model::WebSettings { ignore_cert_errors: true, private_mode: true, ..Default::default() });
        (spec.username, spec.password, spec.domain) = ("max".into(), "geheim".into(), String::new());
        (spec.cred_extra, spec.may_reveal) = (extra, true);
        let (class, title) = (crate::winutil::wide("STATIC"), crate::winutil::wide("Remoteject Web-Praxistest"));
        // SAFETY: nullterminierte Texte, Systemklasse; das Fenster wird unten zerstört
        let h = unsafe { CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class.as_ptr(), title.as_ptr(), WS_POPUP | WS_CLIPCHILDREN, -30000, -30000, 900, 620, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        let mut tab = super::WebTab::pending(format!("http://127.0.0.1:{port}/"), false);
        let mut seen = Vec::new();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(40);
        while !done(&tab, &seen) && std::time::Instant::now() < end {
            tab.ensure(h as _, &spec).expect("Ansicht");
            tab.pane.place((0, 0, 900, 620), true);
            seen.extend(rx.try_iter());
            seen.extend(tab.take_note().map(|n| format!("note: {n:?}")));
            // SAFETY: übliche Nachrichtenschleife des eigenen Threads
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(tab);
        unsafe { DestroyWindow(h) };
        seen
    }

    /// HTTP-Basic geht auch mit "Zertifikatsfehler ignorieren", und erst, wenn der Server danach fragt.
    #[test]
    #[ignore]
    fn live_basic_with_ignored_certificates() {
        let extra = crate::model::CredentialExtra { web_auth_mode: 1, ..Default::default() };
        let seen = live("<p>ok</p>", extra, |s| s.iter().any(|l| l.contains("Basic ")));
        assert!(seen[0].starts_with("GET / ") && !seen[0].contains("Basic"), "{seen:?}");
        assert!(seen.iter().any(|l| l.starts_with("GET / ") && l.ends_with(": Basic bWF4OmdlaGVpbQ==")), "{seen:?}");
    }

    /// Anmeldung in zwei Schritten ohne Seitenwechsel: erst der Benutzer, das Kennwortfeld erscheint
    /// danach.
    #[test]
    #[ignore]
    fn live_two_steps_on_one_page() {
        const PAGE: &str = "<form id=f onsubmit=\"event.preventDefault();var q=document.getElementById('p');if(q.style.display){q.style.display='';u.style.display='none'}else fetch('/in?'+u.value+'='+q.value)\">\
            <input id=u name=user><input id=p type=password style='display:none'><button>Weiter</button></form>";
        for pass_id in ["", "p"] {
            let extra = crate::model::CredentialExtra { web_auth_mode: 2, web_user_element: "u".into(), web_pass_element: pass_id.into(), web_auto_submit: true, ..Default::default() };
            let seen = live(PAGE, extra, |s| s.iter().any(|l| l.contains("/in?")));
            assert_eq!(seen.iter().filter(|l| l.contains("/in?")).collect::<Vec<_>>(), ["GET /in?max=geheim HTTP/1.1 "], "{seen:?}");
        }
    }

    /// Das Skript meldet, was es eingefüllt hat, und auch, wenn es kein Feld fand.
    #[test]
    #[ignore]
    fn live_reports_what_was_filled() {
        let extra = || crate::model::CredentialExtra { web_auth_mode: 2, ..Default::default() };
        let done = |s: &[String]| s.iter().any(|l| l.starts_with("note:"));
        let notes = |page| live(page, extra(), done).into_iter().filter(|l| l.starts_with("note:")).collect::<Vec<_>>();
        assert_eq!(notes("<form><input name=user><input type=password></form>"), ["note: Filled { user: true, pass: true, otp: false }"]);
        assert_eq!(notes("<p>angemeldet</p>"), ["note: NotFound { asked: false }"]);
    }

    /// Adressleiste: öffnet Getipptes, geht zurück und vor und folgt der Seite auch ohne neues Laden (`pushState`).
    #[test]
    #[ignore]
    fn live_address_bar() {
        const PAGE: &str = "<script>if(location.pathname==='/drei')setTimeout(function(){history.pushState(0,'','/eigen')},50)</script>";
        // Schritt: Pfad, geht zurück, geht vor
        const STEPS: [(&str, bool, bool); 5] = [("", false, false), ("zwei", true, false), ("", false, true), ("zwei", true, false), ("eigen", true, false)];
        let (mut step, mut last) = (0, String::new());
        let (start, mut since) = (std::time::Instant::now(), std::time::Instant::now());
        live_with(PAGE, Default::default(), |tab, _| {
            let (a, (back, forward)) = (tab.address(), tab.history());
            let (server, path) = a.trim_start_matches("http://").split_once('/').unwrap();
            last = format!("Schritt {step}: {path} {back} {forward}");
            // Kurz stehen lassen: WebView2 meldet die Adresse, bevor die Seite fertig ist
            if !tab.pane.exists() || (path, back, forward) != STEPS[step] {
                since = std::time::Instant::now();
            } else if since.elapsed().as_millis() > 400 {
                match step {
                    0 => {
                        assert!(tab.open("javascript:document.title='x'").is_err());
                        tab.open(&format!("{server}/zwei")).unwrap();
                    }
                    1 => tab.go(false),
                    2 => tab.go(true),
                    3 => tab.open(&format!("{server}/drei")).unwrap(),
                    _ => return true,
                }
                step += 1;
            }
            start.elapsed().as_secs() > 15
        });
        assert_eq!(last, "Schritt 4: eigen true false");
    }

    /// Rückmeldung zum Einfüllen: nur feste Wörter, der Host kommt nie aus der Nachricht.
    #[test]
    fn fill_notes() {
        use super::FillNote::{self, *};
        assert_eq!(FillNote::parse("fill:up", "a.test"), Some(Filled { user: true, pass: true, otp: false }));
        assert_eq!(FillNote::parse("fill:o", "a.test"), Some(Filled { user: false, pass: false, otp: true }));
        assert_eq!(FillNote::parse("fill:none!", "a.test"), Some(NotFound { asked: true }));
        assert_eq!(FillNote::parse("fill:host", "login.test"), Some(OtherHost("login.test".into())));
        for bad in ["otp", "fill:", "fill:<b>", "fill:host evil.test"] {
            assert_eq!(FillNote::parse(bad, "a.test"), None, "{bad}");
        }
        assert!(OtherHost("login.test".into()).message().1.contains("login.test"));

        let mut tab = super::WebTab::pending("https://a.test".into(), false);
        let mut say = |n: &FillNote| {
            *tab.note.lock().unwrap() = Some(n.clone());
            tab.take_note()
        };
        let (none, full) = (NotFound { asked: false }, Filled { user: true, pass: true, otp: false });
        assert!(say(&none).is_some() && say(&none).is_none(), "nicht zweimal dasselbe");
        assert!(say(&full).is_some() && say(&none).is_none(), "nach der Anmeldung ist kein Feld normal");
        assert!(say(&full).is_some(), "erneut eingefüllt");
        assert!(say(&NotFound { asked: true }).is_some() && say(&NotFound { asked: true }).is_some(), "auf Knopfdruck immer eine Antwort");
    }

    /// Adressleiste: nur http und https, nichts, was in der offenen Seite liefe oder Dateien zeigte
    #[test]
    fn typed_addresses() {
        let on = |typed: &str| super::typed_url(typed, "https://portal.example.com:8443/start");
        for (typed, url) in [
            (" https://a.test/x?y=1#z ", "https://a.test/x?y=1#z"),
            ("HTTP://a.test", "HTTP://a.test"),
            ("switch01", "http://switch01"),
            ("10.0.0.5:8080/login", "http://10.0.0.5:8080/login"),
            ("fe80::1", "http://[fe80::1]"),
            ("[fe80::1]:8443/x", "http://[fe80::1]:8443/x"),
            ("a.test/go?to=https://b.test", "http://a.test/go?to=https://b.test"),
            ("Portal.example.com/admin", "https://Portal.example.com/admin"),
            ("bücher.example", "http://bücher.example"),
        ] {
            assert_eq!(on(typed).as_deref(), Some(url), "{typed}");
        }
        for bad in ["", "  ", "javascript:alert(1)", "JavaScript://%0aalert(1)", "view-source:https://a.test", "file:///C:/Windows", "C:\\Windows", "data:text/html,x", "about:blank", "edge://settings", "http://", "https:///x", "zwei worte", "a.test:99999"] {
            assert_eq!(on(bad), None, "{bad}");
        }
        assert_eq!(super::typed_url("switch01/x", "http://switch01/"), Some("http://switch01/x".into()));
    }

    #[test]
    fn address_without_login() {
        assert_eq!(super::without_login("http://u:p@host:81/a@b"), "http://host:81/a@b");
        assert_eq!(super::without_login("https://host/?m=a@b.test"), "https://host/?m=a@b.test");
        assert_eq!(super::WebTab::pending("http://u:geheim@host/".into(), true).address(), "http://host/");
    }

    #[test]
    fn origin_of_urls() {
        assert_eq!(super::origin_of("https://Switch01.lan:443/login?x"), "https://switch01.lan");
        assert_eq!(super::origin_of("http://10.0.0.5:8080/a"), "http://10.0.0.5:8080");
        assert_eq!(super::origin_of("http://u:p@host/"), "http://host");
    }
}
