//! Praxistest mit echter WebView2 gegen den Testserver, nur auf Zuruf (öffnet ein Fenster):
//! `cargo test --bin Remoteject vnc::livetest -- --ignored --nocapture --test-threads=1`
//! `REMOTEJECT_LIVE_SHOTS=<Ordner>` speichert Fotos, `REMOTEJECT_VNC_PORT=<Port>` lässt `serve` dort für das
//! Programm selbst laufen (`REMOTEJECT_DIALOG=vnclive`).

use super::testserver::{Auth, TestVnc, COLORS, SIZE};
use super::{board, Question};
use crate::model::VncSettings;
use crate::session::{SessEvent, Sessions};
use crate::winutil::Hwnd;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const PASSWORD: &str = "geheim8x";

fn pump() {
    // SAFETY: übliche Nachrichtenschleife des eigenen Threads
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    std::thread::sleep(Duration::from_millis(10));
}

struct Window(HWND);

impl Window {
    fn new() -> Window {
        let (class, title) = (crate::winutil::wide("STATIC"), crate::winutil::wide("Remoteject VNC-Praxistest"));
        // SAFETY: nullterminierte Texte, Systemklasse; das Fenster lebt bis `drop`
        let h = unsafe { CreateWindowExW(0, class.as_ptr(), title.as_ptr(), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, 120, 120, 900, 620, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        assert!(!h.is_null());
        unsafe { ShowWindow(h, SW_SHOWNORMAL) };
        Window(h)
    }
    /// Neben dem Bildschirm und ohne Fokus, für Tests, die nur das Bild brauchen.
    fn aside() -> Window {
        let (class, title) = (crate::winutil::wide("STATIC"), crate::winutil::wide("Remoteject VNC-Praxistest"));
        // SAFETY: wie `new`
        let h = unsafe { CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class.as_ptr(), title.as_ptr(), WS_POPUP | WS_CLIPCHILDREN, -30000, -30000, 900, 620, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        assert!(!h.is_null());
        unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        Window(h)
    }
    fn client(&self) -> (i32, i32, i32, i32) {
        let mut r = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.0, &mut r) };
        (0, 0, r.right, r.bottom)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

struct Live {
    win: Window,
    sessions: Sessions,
    id: u64,
    connected: bool,
    errors: Vec<String>,
    closed: bool,
    visible: bool,
}

impl Live {
    fn start(port: u16, settings: VncSettings) -> Live {
        Live::start_in(Window::new(), port, settings)
    }

    fn start_in(win: Window, port: u16, settings: VncSettings) -> Live {
        let mut spec = super::tests::spec(VncSettings { port, ..settings });
        spec.host = "127.0.0.1".into();
        let mut sessions = Sessions::default();
        let id = sessions.start(spec, false).expect("Start");
        Live { win, sessions, id, connected: false, errors: Vec::new(), closed: false, visible: true }
    }

    fn tick(&mut self) {
        let r = self.win.client();
        for e in self.sessions.tick(Some(self.win.0 as Hwnd), Some(r), self.visible.then_some(self.id), false, false) {
            match e {
                SessEvent::Connected(_) => self.connected = true,
                SessEvent::Error(_, e) => self.errors.push(e),
                SessEvent::Closed { .. } => self.closed = true,
                _ => {}
            }
        }
        pump();
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Live) -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            self.tick();
            if done(self) {
                return;
            }
            assert!(Instant::now() < end, "{what}: verbunden {}, zu {}, Fehler {:?}, Frage {:?}", self.connected, self.closed, self.errors, self.sessions.vnc_mut(self.id).map(|v| v.question().cloned()));
        }
    }

    fn vnc(&mut self) -> &mut super::VncTab {
        self.sessions.vnc_mut(self.id).expect("Ansicht")
    }

    /// Anmelden wie `dialogs::vnc::ask_pending`
    fn sign_in(&mut self, password: &str) {
        self.until("Frage nach dem Kennwort", |l| matches!(l.vnc().question(), Some(Question::Credentials { user: false, password: true, open: false })));
        self.vnc().trust();
        self.vnc().send_credentials("", password);
    }

    /// Wartet, bis alle vier Farbflächen eingepasst zu sehen sind.
    fn wait_picture(&mut self, name: &str) {
        let end = Instant::now() + Duration::from_secs(15);
        while quadrants(&self.shot(name)) != COLORS {
            assert!(Instant::now() < end, "{name}: {:?}", quadrants(&self.shot(name)));
            self.tick();
        }
    }

    /// Wie der Knopf "Screenshot": nur die Ansicht der Sitzung.
    fn session_shot(&self) -> (u32, u32, Vec<u8>) {
        self.sessions.capture_shown(self.id).expect("Screenshot der Sitzung")
    }

    fn shot(&self, name: &str) -> (u32, u32, Vec<u8>) {
        let img = crate::winutil::capture(self.win.0 as Hwnd).expect("Foto");
        if let Some(dir) = std::env::var_os("REMOTEJECT_LIVE_SHOTS") {
            let _ = image::save_buffer(std::path::Path::new(&dir).join(name), &img.2, img.0, img.1, image::ColorType::Rgba8);
        }
        img
    }
}

/// Farben in der Mitte der vier Flächen, wenn das Bild eingepasst in der Mitte steht.
fn quadrants(img: &(u32, u32, Vec<u8>)) -> Vec<[u8; 3]> {
    let (w, h) = (img.0 as f32, img.1 as f32);
    let k = (w / SIZE.0 as f32).min(h / SIZE.1 as f32);
    let (pw, ph) = (SIZE.0 as f32 * k, SIZE.1 as f32 * k);
    [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)]
        .iter()
        .map(|(x, y)| {
            let (px, py) = (((w - pw) / 2.0 + pw * x) as usize, ((h - ph) / 2.0 + ph * y) as usize);
            let i = (py * img.0 as usize + px) * 4;
            [img.2[i], img.2[i + 1], img.2[i + 2]]
        })
        .collect()
}

/// Tastenanschlag an das Fenster des Browsers, das den Fokus hat.
fn press(win: &Window, vk: u16) {
    unsafe extern "system" fn find(h: HWND, out: windows_sys::Win32::Foundation::LPARAM) -> i32 {
        if crate::winutil::window_class(h as Hwnd) == "Chrome_WidgetWin_1" {
            *(out as *mut HWND) = h;
            return 0;
        }
        1
    }
    let mut h: HWND = std::ptr::null_mut();
    // SAFETY: `h` lebt über die Aufzählung hinaus, gesucht wird nur unter dem eigenen Fenster
    unsafe {
        EnumChildWindows(win.0, Some(find), &mut h as *mut HWND as isize);
        assert!(!h.is_null(), "Browserfenster");
        let scan = windows_sys::Win32::UI::Input::KeyboardAndMouse::MapVirtualKeyW(vk as u32, 0) as isize;
        PostMessageW(h, WM_KEYDOWN, vk as usize, 1 | scan << 16);
        PostMessageW(h, WM_KEYUP, vk as usize, 1 | scan << 16 | 3 << 30);
    }
}

fn data_dir() -> std::sync::MutexGuard<'static, ()> {
    let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("REMOTEJECT_DATA", std::env::temp_dir().join(format!("rdpm-vnc-live-{}", std::process::id())));
    g
}

/// Toolbar > Screenshot nimmt auch die Ansicht einer VNC-Sitzung auf (Webseiten genauso, dieselbe
/// `Pane`), auch gleich nachdem ein Menü darüber lag.
#[test]
#[ignore = "echte WebView2, Fenster neben dem Bildschirm"]
fn session_screenshot() {
    let _g = data_dir();
    let srv = TestVnc::start(Auth::Password(PASSWORD.into()));
    let mut l = Live::start_in(Window::aside(), srv.port, VncSettings { shared: true, disable_clipboard: true, ..Default::default() });
    l.sign_in(PASSWORD);
    l.until("verbunden", |l| l.connected);
    let end = Instant::now() + Duration::from_secs(15);
    while quadrants(&l.session_shot()) != COLORS {
        assert!(Instant::now() < end, "{:?}", quadrants(&l.session_shot()));
        l.tick();
    }
    let r = l.win.client();
    assert_eq!((l.session_shot().0, l.session_shot().1), (r.2 as u32, r.3 as u32));
    // Das Loch eines Menüs fehlt im Bild, danach ist es wieder da
    l.sessions.set_cutouts(vec![(0, 0, r.2 / 2, r.3 / 2)]);
    l.tick();
    let holed = quadrants(&l.session_shot());
    l.sessions.set_cutouts(Vec::new());
    for _ in 0..10 {
        l.tick();
    }
    println!("mit Loch: {holed:?}");
    assert_eq!(quadrants(&l.session_shot()), COLORS);
}

#[test]
#[ignore = "öffnet ein Fenster mit WebView2"]
fn picture_keys_and_clipboard() {
    let _g = data_dir();
    let srv = TestVnc::start(Auth::Password(PASSWORD.into()));
    let mut l = Live::start(srv.port, VncSettings { shared: true, disable_clipboard: false, ..Default::default() });
    l.sign_in(PASSWORD);
    l.until("verbunden", |l| l.connected);
    srv.wait("angemeldet", |l| l.signed_in == 1 && l.shared == Some(true));
    l.wait_picture("praxis-bild.png");

    // Der Fokus kam mit dem Verbinden von selbst in die Sitzung
    l.until("Fokus", |l| l.vnc().focused);
    board::write("Text vom Rechner");
    l.until("Zwischenablage zum Server", |_| srv.log.lock().unwrap().cut == ["Text vom Rechner"]);
    press(&l.win, b'A' as u16);
    l.until("Taste am Server", |_| srv.log.lock().unwrap().keys.contains(&(0x61, false)));
    assert_eq!(srv.log.lock().unwrap().keys, [(0x61, true), (0x61, false)]);
    srv.send_cut(b"Text vom Server");
    l.until("Zwischenablage vom Server", |_| board::read().unwrap().unwrap() == "Text vom Server");

    l.vnc().ctrl_alt_del();
    l.until("Strg+Alt+Entf", |_| srv.log.lock().unwrap().keys.len() == 8);
    assert_eq!(srv.log.lock().unwrap().keys[2..5], [(0xffe3, true), (0xffe9, true), (0xffff, true)]);

    // Ein Menü über der Sitzung schneidet seine Fläche aus, das Bild drumherum bleibt
    l.sessions.set_cutouts(vec![(200, 100, 60, 40)]);
    l.tick();
    let img = l.shot("praxis-menue.png");
    let at = |x: usize, y: usize| { let i = (y * img.0 as usize + x) * 4; [img.2[i], img.2[i + 1], img.2[i + 2]] };
    assert_eq!((at(190, 120), at(230, 120) != COLORS[0]), (COLORS[0], true), "Loch: {:?}", at(230, 120));
    l.sessions.set_cutouts(Vec::new());

    // Nach einem Tabwechsel wieder Fokus in der Sitzung
    l.visible = false;
    // SAFETY: eigenes Fenster
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(l.win.0) };
    l.until("Fokus weg", |l| !l.vnc().focused);
    l.visible = true;
    l.sessions.request_focus(l.id);
    l.until("Fokus nach Tabwechsel", |l| l.vnc().focused);
    press(&l.win, b'C' as u16);
    l.until("Taste nach Tabwechsel", |_| srv.log.lock().unwrap().keys.last() == Some(&(0x63, false)));

    // Nur ansehen: nichts davon kommt mehr an
    l.vnc().set_view_only(true);
    let n = Instant::now() + Duration::from_millis(400);
    l.until("Nur ansehen", |_| Instant::now() > n);
    press(&l.win, b'B' as u16);
    l.vnc().ctrl_alt_del();
    board::write("bleibt hier");
    let n = Instant::now() + Duration::from_secs(1);
    l.until("Pause", |_| Instant::now() > n);
    let log = srv.log.lock().unwrap();
    assert_eq!((log.keys.len(), log.cut.len()), (10, 1), "{log:?}");
    drop(log);

    // Neu verbinden im selben Tab, danach beendet der Server die Verbindung
    l.connected = false;
    l.sessions.vnc_reconnect(l.id);
    // VNC kennt nur 8 Zeichen: was danach kommt, zählt nicht
    l.sign_in(&format!("{PASSWORD}-und-mehr"));
    l.until("wieder verbunden", |l| l.connected);
    srv.kick();
    l.until("Ende", |l| l.closed);
    println!("Fehler beim Trennen durch den Server: {:?}", l.errors);
}

/// Umlaute in der Zwischenablage: Latin-1 wie vorgesehen, UTF-8 mit einem Server wie Krfb (auch
/// gekürzt) und unverändert, sobald die erweiterte Zwischenablage ausgehandelt ist.
#[test]
#[ignore = "öffnet ein Fenster mit WebView2"]
fn clipboard_with_umlauts() {
    let _g = data_dir();
    let chars = |b: &[u8]| b.iter().map(|b| *b as char).collect::<String>();
    let last = |srv: &TestVnc| srv.log.lock().unwrap().cut.last().cloned().unwrap_or_default();
    let get = |l: &mut Live, want: &str| l.until("vom Server", |_| board::read().unwrap().unwrap() == want);
    let put = |l: &mut Live, srv: &TestVnc, text: &str, want: &str| {
        board::write(text);
        l.until("zum Server", |_| last(srv) == want);
    };
    let srv = TestVnc::start(Auth::None);
    for setting in [false, true] {
        let mut l = Live::start(srv.port, VncSettings { disable_clipboard: false, clipboard_utf8: setting, ..Default::default() });
        board::write("");
        l.until("verbunden", |l| l.connected);
        l.vnc().trust();
        l.until("Fokus", |l| l.vnc().focused);
        if setting {
            put(&mut l, &srv, "Haken ä€", &chars("Haken ä€".as_bytes()));
            continue;
        }
        put(&mut l, &srv, "grün €", "grün ?");
        srv.send_cut(b"\xe4 \xf6 \xfc");
        get(&mut l, "ä ö ü");
        put(&mut l, &srv, "weiter Latin-1: ß", "weiter Latin-1: ß");
        let krfb = "@\n€\n|\n\\\nä\nö\nü\nß";
        srv.send_cut(&krfb.as_bytes()[..krfb.chars().count()]);
        get(&mut l, "@\r\n€\r\n|\r\n\\\r\nä\r\nö");
        put(&mut l, &srv, "jetzt UTF-8: ß€😀", &chars("jetzt UTF-8: ß€😀".as_bytes()));

        // Erweitert, aber ohne Ankündigen: noVNC bleibt bei der alten Nachricht, wir bei UTF-8
        srv.announce_extended(false);
        l.until("Antwort auf die Ankündigung", |_| srv.log.lock().unwrap().extended.len() == 1);
        srv.send_cut("ö".as_bytes());
        get(&mut l, "ö");
        put(&mut l, &srv, "immer noch UTF-8: ß", &chars("immer noch UTF-8: ß".as_bytes()));
        srv.announce_extended(true);
        l.until("zweite Antwort", |_| srv.log.lock().unwrap().extended.len() == 2);
        srv.send_cut("ä".as_bytes());
        get(&mut l, "Ã¤");
        let n = srv.log.lock().unwrap().cut.len();
        board::write("ü");
        l.until("Ankündigung des Textes", |_| srv.log.lock().unwrap().extended.contains(&(1 << 27 | 1)));
        assert_eq!(srv.log.lock().unwrap().cut.len(), n, "nicht mehr die alte Nachricht");
    }
}

#[test]
#[ignore = "öffnet ein Fenster mit WebView2"]
fn failures_are_explained() {
    let _g = data_dir();
    let srv = TestVnc::start(Auth::Password(PASSWORD.into()));
    let mut l = Live::start(srv.port, VncSettings::default());
    l.sign_in("falsch");
    l.until("Absage", |l| l.closed);
    assert!(!l.connected && l.errors.len() == 1 && l.errors[0].contains("Kennwort") && l.errors[0].contains("Authentication failed"), "{:?}", l.errors);
    println!("{:?}", l.errors);
    let port = srv.port;
    drop(srv);
    std::thread::sleep(Duration::from_millis(50));
    let mut l = Live::start(port, VncSettings::default());
    l.until("niemand da", |l| l.closed);
    assert!(l.errors.len() == 1 && l.errors[0].contains(&port.to_string()), "{:?}", l.errors);
    println!("{:?}", l.errors);
}

/// "Auflösung des Servers mitändern" gegen Server, die es nicht kennen (Freigabe einer laufenden
/// Arbeitsfläche) oder ablehnen: ohne Wirkung und ohne Meldung, das Anpassen an den Tab geht weiter.
#[test]
#[ignore = "öffnet ein Fenster mit WebView2"]
fn resize_without_support_stays_silent() {
    let _g = data_dir();
    for refuses in [false, true] {
        let srv = TestVnc::start_with(0, Auth::Password(PASSWORD.into()), refuses);
        let mut l = Live::start(srv.port, VncSettings { resize_server: true, ..Default::default() });
        l.sign_in(PASSWORD);
        l.until("verbunden", |l| l.connected);
        l.wait_picture("praxis-aufloesung-1.png");
        // SAFETY: eigenes Fenster
        unsafe { SetWindowPos(l.win.0, std::ptr::null_mut(), 0, 0, 620, 700, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) };
        l.wait_picture("praxis-aufloesung-2.png");
        let n = Instant::now() + Duration::from_secs(1);
        l.until("Pause", |_| Instant::now() > n);
        let log = srv.log.lock().unwrap();
        assert!(!l.closed && l.errors.is_empty() && log.unknown.is_empty() && log.clients == 1, "{:?} {log:?}", l.errors);
        assert_eq!(log.resizes > 0, refuses, "{log:?}");
        println!("lehnt ab: {refuses}, Wünsche: {}", log.resizes);
    }
}

/// Anmeldeart RSA-AES: noVNC meldet den Schlüssel und schickt bis zur Bestätigung nichts.
#[test]
#[ignore = "öffnet ein Fenster mit WebView2"]
fn server_key_waits_for_approval() {
    let _g = data_dir();
    let mut key = 2048u32.to_be_bytes().to_vec();
    key.extend((0..256u32).map(|i| (i * 7 + 129) as u8 | 1));
    key.extend(std::iter::repeat_n(0, 253).chain([1, 0, 1]));
    let srv = TestVnc::start(Auth::Key(key.clone()));
    let mut l = Live::start(srv.port, VncSettings::default());
    l.until("Schlüssel", |l| matches!(l.vnc().question(), Some(Question::Key(_))));
    assert_eq!(l.vnc().question(), Some(&Question::Key(super::Fingerprint::of(&key))));
    let n = Instant::now() + Duration::from_secs(1);
    l.until("Pause", |_| Instant::now() > n);
    assert_eq!(srv.log.lock().unwrap().after_key, 0, "vor der Antwort geht nichts hinaus");
    l.vnc().trust();
    l.until("Schlüssel des Clients", |_| srv.log.lock().unwrap().after_key >= 4 + 512);
}

/// Anmeldung im Klartext: noVNC meldet die Art, vor dem Ja kommt beim Server nichts an.
#[test]
#[ignore = "öffnet ein Fenster mit WebView2"]
fn plain_sign_in_waits_for_consent() {
    let _g = data_dir();
    for auth in [Auth::Plain, Auth::Unix] {
        let srv = TestVnc::start(auth);
        let mut l = Live::start(srv.port, VncSettings::default());
        l.until("Frage nach der Anmeldung", |l| matches!(l.vnc().question(), Some(Question::Credentials { user: true, password: true, open: true })));
        l.vnc().trust();
        l.vnc().send_credentials("tester", "offen");
        let n = Instant::now() + Duration::from_secs(1);
        l.until("Pause", |_| Instant::now() > n);
        assert!(srv.log.lock().unwrap().plain.is_empty());
        l.vnc().accept_open();
        l.vnc().send_credentials("tester", "offen");
        l.until("verbunden", |l| l.connected);
        assert_eq!(srv.log.lock().unwrap().plain, [("tester".to_string(), "offen".to_string())]);
        l.wait_picture("praxis-klartext.png");
    }
}

/// Durch den SSH-Tunnel mit dem echten ssh.exe: erst fragt ssh (neuer Server, dann das Kennwort nach
/// einem falschen hinterlegten), dann der VNC-Server. Bild und Tasten gehen durch den Tunnel, mit der
/// Sitzung endet auch ssh.
#[test]
#[ignore = "öffnet ein Fenster mit WebView2"]
fn through_the_ssh_tunnel() {
    use super::ssh::{tests as ssh_tests, AskKind};
    use super::sshserver::{Config, Login, TestSsh};
    let _g = data_dir();
    let dir = ssh_tests::test_dir("live");
    let srv = TestVnc::start(Auth::Password(PASSWORD.into()));
    let ssh = TestSsh::start(Config { banner: "Willkommen\n".into(), ..Config::new(Login::Password("ssh-geheim".into())) });
    let mut l = Live::start(srv.port, VncSettings { shared: true, ssh_tunnel: true, ssh_port: ssh.port, ssh_user: "tester".into(), ssh_password: "alt".into(), ..Default::default() });
    l.vnc().ssh_first = ssh_tests::isolated(&dir);
    l.until("Frage nach dem Hostschlüssel", |l| matches!(l.vnc().question(), Some(Question::Ssh(a)) if a.kind == AskKind::HostKey && a.text.contains("SHA256:")));
    // Auch wer sich Zeit lässt, kommt weiter: die Seite wartet
    let n = Instant::now() + Duration::from_secs(5);
    l.until("Pause", |_| Instant::now() > n);
    assert!(ssh.log.lock().unwrap().tried.is_empty() && srv.log.lock().unwrap().clients == 0);
    l.vnc().answer_ssh("yes");
    l.until("Frage nach dem Kennwort", |l| matches!(l.vnc().question(), Some(Question::Ssh(a)) if a.kind == AskKind::Secret && a.again));
    l.vnc().answer_ssh("ssh-geheim");
    l.sign_in(PASSWORD);
    l.until("verbunden", |l| l.connected);
    l.wait_picture("praxis-tunnel.png");
    l.until("Fokus", |l| l.vnc().focused);
    press(&l.win, b'A' as u16);
    l.until("Taste am Server", |_| srv.log.lock().unwrap().keys.contains(&(0x61, false)));
    assert_eq!(ssh.log.lock().unwrap().targets, [("127.0.0.1".to_string(), srv.port as u32)]);

    ssh.kick();
    l.until("Ende", |l| l.closed);
    assert!(l.errors.len() == 1 && l.errors[0].contains("SSH-Verbindung"), "{:?}", l.errors);
    println!("{:?}", l.errors);
    let _ = std::fs::remove_dir_all(dir);
}

/// Testserver für das Programm selbst, läuft 60 s.
#[test]
#[ignore = "nur für Fotos des Programms"]
fn serve() {
    let Some(port) = std::env::var("REMOTEJECT_VNC_PORT").ok().and_then(|p| p.parse().ok()) else { return };
    let srv = TestVnc::start_on(port, Auth::Password(PASSWORD.into()));
    std::thread::sleep(Duration::from_secs(60));
    println!("{:?}", srv.log.lock().unwrap());
}

/// Basic-Anmeldung einer Webseite: die Anmeldedaten bekommt der Host der Verbindung, nicht das Ziel seiner Umleitung, und bei
/// falschem Kennwort gibt es keine Schleife.
#[test]
#[ignore = "öffnet WebView2"]
fn basic_sign_in_stays_on_its_host() {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};
    type Seen = Arc<Mutex<Vec<Option<String>>>>;
    // Antwortet ohne Anmeldung mit 401, sonst mit `then`; merkt sich je Anfrage nach "/" die Anmeldung
    fn site(then: String) -> (u16, Seen) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (port, seen) = (l.local_addr().unwrap().port(), Seen::default());
        let log = seen.clone();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let mut buf = [0u8; 8192];
                let n = c.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let auth = head.lines().find_map(|l| l.to_ascii_lowercase().starts_with("authorization:").then(|| l[14..].trim().to_string()));
                if head.starts_with("GET / ") {
                    log.lock().unwrap().push(auth.clone());
                }
                let r = if auth.is_some() { then.as_str() } else { "" };
                let r = if r.is_empty() { "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"" } else { r };
                let _ = write!(c, "{r}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        (port, seen)
    }
    let _g = data_dir();
    let (far, far_seen) = site(String::new());
    let (near, near_seen) = site(format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{far}/"));
    let (wrong, wrong_seen) = site(String::new());
    let open = |port: u16, until: &dyn Fn() -> bool| {
        let win = Window::aside();
        let mut spec = super::tests::spec(VncSettings::default());
        (spec.protocol, spec.settings) = (crate::model::Protocol::Web, crate::model::ProtoSettings::Web(crate::model::WebSettings { private_mode: true, ..Default::default() }));
        (spec.username, spec.password, spec.cred_extra.web_auth_mode) = ("anna".into(), "geheim".into(), 1);
        let mut tab = crate::web::WebTab::pending(format!("http://127.0.0.1:{port}/"), false);
        assert!(tab.ensure(win.0 as Hwnd, &spec).unwrap());
        tab.pane.place(win.client(), true);
        let end = Instant::now() + Duration::from_secs(20);
        while !until() && Instant::now() < end {
            pump();
        }
        let more = Instant::now() + Duration::from_secs(3);
        while Instant::now() < more {
            pump();
        }
    };
    open(near, &|| !far_seen.lock().unwrap().is_empty());
    let sent = near_seen.lock().unwrap().iter().flatten().next().cloned();
    assert_eq!(sent.as_deref(), Some("Basic YW5uYTpnZWhlaW0="), "eigener Host");
    let far = far_seen.lock().unwrap().clone();
    assert!(!far.is_empty() && far.iter().all(Option::is_none), "fremder Host: {far:?}");
    open(wrong, &|| wrong_seen.lock().unwrap().iter().flatten().count() > 0);
    assert_eq!(wrong_seen.lock().unwrap().iter().flatten().count(), 1, "nur ein Versuch");
}
