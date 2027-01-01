//! Der Wirt: ein unsichtbarer Prozess je Sitzung und Ordner, ohne Adminrechte. Er hält das Symbol im Infobereich und öffnet das
//! Fenster, beim Dienst mit Adminrechten. Ist beides zu, endet er.
//!
//! Nur er schreibt den Autostart: das Fenster läuft womöglich unter einem anderen Adminkonto, dessen Registry wäre die falsche.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::OnceLock;

use frameject::i18n::t;
use frameject::winutil::wide;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};
use windows_sys::Win32::System::Threading::GetProcessId;
use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::app;
use crate::control::{Action, Status, Target};
use crate::win::{self, Handle};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

/// Nachrichten an das Fenster des Wirts
const WM_TRAY: u32 = WM_APP + 1;
/// Fenster öffnen, von einem zweiten Aufruf
const WM_OPEN: u32 = WM_APP + 2;
/// Das Fenster ist zu
const WM_CLOSED: u32 = WM_APP + 3;
/// `WPARAM` 0: Symbol aus, 1: an, 2: nur fragen. Antwort: 1 aus, 2 an
const WM_ICON: u32 = WM_APP + 4;
const WM_STATUS: u32 = WM_APP + 5;
const ICON_ON: LRESULT = 2;

static TARGET: OnceLock<Target> = OnceLock::new();
static WND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// Zuletzt gesehener Zustand des Servers
static STATUS: AtomicU32 = AtomicU32::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);
static SHOWN: AtomicBool = AtomicBool::new(false);
/// Hat der Infobereich das Symbol angenommen? Gleich nach der Anmeldung ist der Explorer manchmal noch nicht so weit
static UP: AtomicBool = AtomicBool::new(false);
/// Kennung des Fensterprozesses, 0 ohne
static OPEN: AtomicU32 = AtomicU32::new(0);
static OPENING: AtomicBool = AtomicBool::new(false);

/// Unterscheidet Verwaltungen aus verschiedenen Ordnern.
fn id(target: &Target) -> String {
    use sha2::Digest;
    let dir = target.dir.canonicalize().unwrap_or_else(|_| target.dir.clone()).to_string_lossy().to_lowercase();
    sha2::Sha256::digest(dir.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn class(target: &Target) -> Vec<u16> {
    wide(&format!("RemotejectServerManager-{}", id(target)))
}

/// Holt das offene Fenster nach vorn.
pub fn show_event(target: &Target) -> Option<Handle> {
    win::event(&format!("Local\\RemotejectServerManager-show-{}", id(target)), false)
}

fn quit_name(target: &Target) -> String {
    format!("Global\\RemotejectServerManager-quit-{}", id(target))
}

/// Gesetzt von `--quit`. Besteht, solange Wirt oder Fenster laufen.
pub fn quit_event(target: &Target) -> Option<Handle> {
    win::event(&quit_name(target), true)
}

fn find(target: &Target) -> HWND {
    // SAFETY: der Text ist abgeschlossen und lebt bis zum Ende des Aufrufs.
    unsafe { FindWindowW(class(target).as_ptr(), std::ptr::null()) }
}

fn ask(target: &Target, wp: WPARAM) -> Option<bool> {
    let (h, mut out) = (find(target), 0);
    // SAFETY: das Ergebnis passt in `out`, ein verschwundenes Fenster gibt 0.
    let ok = !h.is_null() && unsafe { SendMessageTimeoutW(h, WM_ICON, wp, 0, SMTO_ABORTIFHUNG, 3000, &mut out) } != 0;
    (ok && out != 0).then_some(out as LRESULT == ICON_ON)
}

/// Ist das Symbol an? `None` ohne Wirt.
pub fn icon_shown(target: &Target) -> Option<bool> {
    ask(target, 2)
}

/// Symbol ein- oder ausblenden, mit dem Autostart. Antwort wie `icon_shown`.
pub fn show_icon(target: &Target, on: bool) -> Option<bool> {
    ask(target, on as WPARAM)
}

/// Name im Autostart; der Server im Ordner und der Dienst können beide eins haben.
fn run_name(target: &Target) -> String {
    if target.service { "Remoteject-Server-Manager".into() } else { format!("Remoteject-Server-Manager-{}", &id(target)[..8]) }
}

fn autostart(target: &Target) -> bool {
    // SAFETY: alle Texte sind abgeschlossen, gelesen wird nichts.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide(&run_name(target)).as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == 0 }
}

fn set_autostart(target: &Target, on: bool) {
    let (key, name) = (wide(RUN_KEY), wide(&run_name(target)));
    // SAFETY: alle Texte sind abgeschlossen, die Länge ist die des Werts in Bytes.
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let value = wide(&format!("\"{}\" --tray", exe.display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, value.as_ptr().cast(), value.len() as u32 * 2);
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
        }
    }
}

fn target() -> &'static Target {
    TARGET.get().expect("gesetzt in run")
}

fn code(s: Status) -> u32 {
    1 + [Status::Stopped, Status::Starting, Status::Running, Status::Stopping, Status::Foreign, Status::Missing].iter().position(|x| *x == s).unwrap_or(0) as u32
}

fn seen() -> Status {
    [Status::Stopped, Status::Starting, Status::Running, Status::Stopping, Status::Foreign, Status::Missing][(STATUS.load(Ordering::Relaxed).max(1) - 1) as usize]
}

fn post(msg: u32) {
    // SAFETY: an ein verschwundenes Fenster geht die Nachricht ins Leere.
    unsafe { PostMessageW(WND.load(Ordering::Relaxed) as HWND, msg, 0, 0) };
}

/// Der Wirt selbst. Läuft schon einer, öffnet der das Fenster.
pub fn run(this: Target, open: bool) {
    let other = find(&this);
    if !other.is_null() {
        if open {
            // SAFETY: beide Aufrufe nehmen auch ein eben verschwundenes Fenster hin. Ohne die Erlaubnis bliebe das Fenster hinten
            unsafe {
                let mut pid = 0;
                GetWindowThreadProcessId(other, &mut pid);
                AllowSetForegroundWindow(pid);
                PostMessageW(other, WM_OPEN, 0, 0);
            }
        }
        return;
    }
    let (on, class) = (autostart(&this), class(&this));
    if !open && !on {
        return;
    }
    let quit = quit_event(&this);
    let _ = TARGET.set(this);
    // SAFETY: gewöhnliche Fensterschleife, alle Texte leben bis zum Ende.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        // Kein reines Nachrichtenfenster, die bekommen "TaskbarCreated" nicht. Gezeigt wird es nie
        let h = CreateWindowExW(WS_EX_TOOLWINDOW, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
        if h.is_null() {
            return win::error_box(&std::io::Error::last_os_error().to_string());
        }
        WND.store(h as isize, Ordering::Relaxed);
        let created = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        TASKBAR_CREATED.store(created, Ordering::Relaxed);
        // Mit Adminrechten gestartet kämen Explorer und ein zweiter Aufruf sonst nicht durch
        for m in [created, WM_OPEN] {
            ChangeWindowMessageFilterEx(h, m, MSGFLT_ALLOW, std::ptr::null_mut());
        }
        STATUS.store(code(target().status()), Ordering::Relaxed);
        if on {
            SHOWN.store(true, Ordering::Relaxed);
            notify(NIM_ADD);
        }
        if let Some(quit) = quit {
            std::thread::spawn(move || {
                quit.wait_forever();
                // Eine laufende Aktion erst zu Ende, mitten im Neustart bliebe der Server unten
                while BUSY.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                post(WM_CLOSE);
                // Offen bis zum Ende des Prozesses: daran sieht `--quit`, dass er noch da ist
                std::mem::forget(quit);
            });
        }
        std::thread::spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            look();
        });
        if open {
            open_window();
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if SHOWN.load(Ordering::Relaxed) {
            notify(NIM_DELETE);
        }
    }
}

/// Sieht nach dem Server, das Symbol ändert sich nur mit seinem Zustand.
fn look() {
    let now = code(target().status());
    if STATUS.swap(now, Ordering::Relaxed) != now || SHOWN.load(Ordering::Relaxed) && !UP.load(Ordering::Relaxed) {
        post(WM_STATUS);
    }
}

fn open_window() {
    let pid = OPEN.load(Ordering::Relaxed);
    if pid != 0 {
        // SAFETY: nimmt jede Kennung hin.
        unsafe { AllowSetForegroundWindow(pid) };
        if let Some(e) = show_event(target()) {
            e.signal();
        }
        return;
    }
    if OPENING.swap(true, Ordering::Relaxed) {
        return;
    }
    // Schon vor dem Fenster angelegt, dann gehört es dem Wirt und er darf es setzen
    static SHOW: OnceLock<Option<Handle>> = OnceLock::new();
    SHOW.get_or_init(|| show_event(target()));
    // In einem eigenen Thread: die UAC-Rückfrage hält den Aufruf auf
    std::thread::spawn(|| {
        let admin = target().service && !win::elevated();
        match win::start_self("--window", admin) {
            Ok(Some(p)) => {
                // SAFETY: das Handle lebt.
                let pid = unsafe { GetProcessId(p.0) };
                OPEN.store(pid, Ordering::Relaxed);
                // Das Recht, nach vorn zu kommen, hat der angeklickte Prozess, also der Wirt
                // SAFETY: nimmt jede Kennung hin.
                unsafe { AllowSetForegroundWindow(pid) };
                OPENING.store(false, Ordering::Relaxed);
                p.wait_forever();
                OPEN.store(0, Ordering::Relaxed);
            }
            Ok(None) => {}
            Err(e) => win::error_box(&e.to_string()),
        }
        OPENING.store(false, Ordering::Relaxed);
        post(WM_CLOSED);
    });
}

/// Aktion aus dem Menü. Beim Dienst macht sie ein eigener Prozess mit Adminrechten, der zeigt auch den Fehler.
fn act(action: Action) {
    if BUSY.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(move || {
        let t = target();
        let result = if t.service && !win::elevated() {
            win::start_self(&format!("--do {}", action.arg()), true).map_err(|e| e.to_string()).map(|p| {
                if let Some(p) = p {
                    p.wait_forever();
                }
            })
        } else {
            t.act(action)
        };
        BUSY.store(false, Ordering::Relaxed);
        look();
        if let Err(e) = result {
            win::error_box(&e);
        }
        post(WM_CLOSED);
    });
}

/// Farbe des Punkts am Symbol.
fn dot(s: Status) -> [u8; 3] {
    match s {
        Status::Running | Status::Foreign => [0x2e, 0xb8, 0x4c],
        Status::Starting | Status::Stopping => [0xf0, 0xa0, 0x20],
        Status::Stopped => [0x90, 0x90, 0x90],
        Status::Missing => [0xd8, 0x38, 0x38],
    }
}

/// Programmsymbol mit dem Zustand unten rechts, als Bild mit `n` Pixeln.
fn picture(n: u32, s: Status) -> image::RgbaImage {
    let logo = image::load_from_memory(crate::LOGO).expect("Programmsymbol").into_rgba8();
    let mut img = image::imageops::resize(&logo, n, n, image::imageops::FilterType::Lanczos3);
    let (r, edge) = (n as f32 * 0.23, (n as f32 * 0.07).max(1.0));
    let c = n as f32 - r - 0.5;
    let [cr, cg, cb] = dot(s);
    for (x, y, p) in img.enumerate_pixels_mut() {
        let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
        // Weißer Rand, damit der Punkt auf jedem Grund zu sehen ist
        for (radius, color) in [(r + edge, [255, 255, 255]), (r, [cr, cg, cb])] {
            let a = (radius - d + 0.5).clamp(0.0, 1.0);
            let mix = |old: u8, new: u8| (old as f32 * (1.0 - a) + new as f32 * a).round() as u8;
            *p = image::Rgba([mix(p[0], color[0]), mix(p[1], color[1]), mix(p[2], color[2]), mix(p[3], 255)]);
        }
    }
    img
}

unsafe fn icon(s: Status) -> HICON {
    let n = GetSystemMetrics(SM_CXSMICON).max(16);
    let bgra: Vec<u8> = picture(n as u32, s).pixels().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
    let mask = vec![0u8; ((n as usize + 15) / 16 * 2) * n as usize];
    CreateIcon(GetModuleHandleW(std::ptr::null()), n, n, 1, 32, mask.as_ptr(), bgra.as_ptr())
}

unsafe fn notify(action: u32) {
    let s = seen();
    let mut d: NOTIFYICONDATAW = std::mem::zeroed();
    d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    d.hWnd = WND.load(Ordering::Relaxed) as HWND;
    d.uID = 1;
    d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = if action == NIM_DELETE { std::ptr::null_mut() } else { icon(s) };
    let tip = wide(&format!("Remoteject-Server: {}", s.text()));
    let n = tip.len().min(d.szTip.len());
    d.szTip[..n].copy_from_slice(&tip[..n]);
    let ok = Shell_NotifyIconW(action, &d) != 0;
    UP.store(ok && action != NIM_DELETE, Ordering::Relaxed);
    // Windows hat seine eigene Kopie
    if !d.hIcon.is_null() {
        DestroyIcon(d.hIcon);
    }
}

unsafe fn show(on: bool) {
    set_autostart(target(), on);
    if SHOWN.swap(on, Ordering::Relaxed) != on {
        notify(if on { NIM_ADD } else { NIM_DELETE });
    }
}

/// Ohne Symbol und ohne Fenster hat der Wirt nichts mehr zu tun.
fn done() -> bool {
    !SHOWN.load(Ordering::Relaxed) && !BUSY.load(Ordering::Relaxed) && OPEN.load(Ordering::Relaxed) == 0 && !OPENING.load(Ordering::Relaxed)
}

unsafe fn menu(h: HWND) {
    const SHOW: usize = 1;
    const HIDE: usize = 2;
    const ACTIONS: usize = 10;
    let m = CreatePopupMenu();
    let add = |id: usize, text: &str, on: bool| AppendMenuW(m, if on { MF_STRING } else { MF_STRING | MF_GRAYED }, id, wide(text).as_ptr());
    add(SHOW, t("Verwaltung öffnen", "Open manager"), true);
    SetMenuDefaultItem(m, SHOW as u32, 0);
    AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
    let (s, busy) = (seen(), BUSY.load(Ordering::Relaxed));
    for (i, (action, _, text)) in app::actions().into_iter().enumerate() {
        add(ACTIONS + i, text, !busy && s.allows(action));
    }
    AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
    add(HIDE, t("Symbol ausblenden", "Hide icon"), true);
    let mut p = POINT { x: 0, y: 0 };
    GetCursorPos(&mut p);
    SetForegroundWindow(h);
    let picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, h, std::ptr::null()) as usize;
    DestroyMenu(m);
    // Sonst bleibt das Menü beim nächsten Mal nicht immer stehen (so verlangt es Windows bei Tray-Menüs)
    PostMessageW(h, WM_NULL, 0, 0);
    match picked {
        SHOW => open_window(),
        HIDE => {
            show(false);
            if done() {
                DestroyWindow(h);
            }
        }
        i if i >= ACTIONS => act(app::actions()[i - ACTIONS].0),
        _ => {}
    }
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            match (lp & 0xffff) as u32 {
                WM_LBUTTONDBLCLK => open_window(),
                WM_RBUTTONUP => menu(h),
                _ => {}
            }
            0
        }
        WM_OPEN => {
            open_window();
            0
        }
        WM_CLOSED => {
            if done() {
                DestroyWindow(h);
            }
            0
        }
        WM_ICON => {
            if wp < 2 {
                show(wp == 1);
            }
            if SHOWN.load(Ordering::Relaxed) { ICON_ON } else { 1 }
        }
        WM_STATUS => {
            if SHOWN.load(Ordering::Relaxed) {
                notify(if UP.load(Ordering::Relaxed) { NIM_MODIFY } else { NIM_ADD });
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        // Der Explorer ist neu gestartet, das Symbol war mit ihm weg
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            if SHOWN.load(Ordering::Relaxed) {
                notify(NIM_ADD);
            }
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// Was `--quit` beendet hat und `--resume` wieder startet, je Benutzer.
fn resume_file(target: &Target) -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_else(|| ".".into())).join("Remoteject-Server").join(format!("resume-{}", id(target)))
}

/// Vor Update und Deinstallation: Symbol und Fenster zu, den Server im Ordner anhalten. Sonst wären ihre Dateien gesperrt.
pub fn quit(target: &Target, remove: bool) {
    let mut was = vec![];
    if let Some(e) = win::existing_event(&quit_name(target)) {
        if autostart(target) {
            was.push("tray");
        }
        e.signal();
        drop(e);
        // Ein Neustart darf erst fertig werden
        for _ in 0..450 {
            if win::existing_event(&quit_name(target)).is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    if !target.service && target.status() == Status::Running && target.act(Action::Stop).is_ok() {
        was.push("server");
    }
    let file = resume_file(target);
    if remove {
        set_autostart(target, false);
        let _ = std::fs::remove_file(file);
    } else if !was.is_empty() {
        let _ = file.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(file, was.join(" "));
    }
}

/// Nach dem Update.
pub fn resume(target: &Target) {
    let file = resume_file(target);
    let was = std::fs::read_to_string(&file).unwrap_or_default();
    let _ = std::fs::remove_file(file);
    if was.contains("server") {
        let _ = target.act(Action::Start);
    }
    if was.contains("tray") {
        let _ = win::start_self("--tray", false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_survives_the_number() {
        for s in [Status::Stopped, Status::Starting, Status::Running, Status::Stopping, Status::Foreign, Status::Missing] {
            STATUS.store(code(s), Ordering::Relaxed);
            assert_eq!(seen(), s);
        }
    }

    /// Der Punkt sitzt ganz im Bild, auch im kleinsten.
    #[test]
    fn icon_shows_the_state() {
        for n in [16, 20, 24, 32] {
            let (run, stop) = (picture(n, Status::Running), picture(n, Status::Stopped));
            assert_eq!(run.get_pixel(0, 0), stop.get_pixel(0, 0));
            let at = n - (n as f32 * 0.23) as u32 - 1;
            assert_eq!(&run.get_pixel(at, at).0, &[0x2e, 0xb8, 0x4c, 255], "{n}");
        }
    }

    #[test]
    fn folders_do_not_share_a_host() {
        let d = crate::control::tests::folder("host");
        let (a, b) = (Target::folder(&d), Target::folder(&std::env::temp_dir()));
        assert_ne!(id(&a), id(&b));
        assert_eq!(id(&a), id(&Target::folder(&PathBuf::from(d.display().to_string().to_uppercase()))));
        assert_eq!(icon_shown(&a), None, "kein Wirt");
        let _ = std::fs::remove_dir_all(&d);
    }
}
