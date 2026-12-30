//! Eigenes Fenster für das RDP-Steuerelement (gelöste Sitzung). Ein schlichtes Win32-Fenster ohne
//! Besitzer: Rahmen mit Minimieren/Maximieren/Schließen, Programmsymbol, Taskleisteneintrag. Das
//! Steuerelement wird später hineingehängt (`rdp_ax`); die Fensterprozedur läuft über die
//! Nachrichtenschleife des UI-Threads (winit, sie verteilt an alle Fenster des Threads), eine
//! eigene Schleife gibt es nicht.

use crate::i18n::t;
use crate::winutil::{wide, Hwnd};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, GetStockObject, BLACK_BRUSH, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, AppendMenuW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMenu, GetWindow, SetWindowPos, GW_CHILD, SWP_NOACTIVATE, SWP_NOZORDER, IsIconic, IsWindow, LoadCursorW, LoadIconW, RegisterClassW, SetForegroundWindow, ShowWindow, IDC_ARROW, MF_SEPARATOR, MF_STRING, SIZE_MINIMIZED,
    SC_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_HIDE, SW_SHOWNA, SW_SHOWNORMAL, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_EXITSIZEMOVE, WM_NCDESTROY, WM_SETFOCUS, WM_SIZE, WM_SYSCOMMAND, WNDCLASSW, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};

/// Befehls-ID des Systemmenü-Eintrags "In Tab zurückholen". Eigene Einträge liegen unter 0xF000
/// (ab dort die SC_*-Systembefehle) und kommen in `WM_SYSCOMMAND` unmaskiert an.
pub(crate) const ID_REDOCK: u32 = 0x0010;
const CLASS_NAME: &str = "RemotejectRdpWindow";
/// Innenmaß, wenn keine gültige Auflösung vorliegt.
const DEFAULT_CLIENT: (i32, i32) = (1280, 800);

/// Ereignisse aus der Fensterprozedur, die die Sitzung abholt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinEvent {
    Close,
    Redock,
    Activated,
    Resized,
    /// Maximieren in einer Sitzung mit Art "Vollbild": zurück ins Vollbild
    Maximize,
    /// "Wiederherstellen" in der eigenen Leiste: Vollbild verlassen
    LeaveFullscreen,
    /// Leiste nach unten oder über den Monitor hinaus gezogen: Vollbild aus, Fenster hängt an der Maus
    Detach { x: i32, y: i32 },
    /// Losgelöstes Fenster losgelassen: wieder Vollbild, auf dem Monitor, wo es jetzt steht
    Dropped,
}

thread_local! {
    /// Ereignisse je Fenster. Die Fensterprozedur läuft im UI-Thread, der auch die Sitzungen hält.
    static EVENTS: RefCell<HashMap<isize, Vec<WinEvent>>> = RefCell::new(HashMap::new());
    /// Fenster von Sitzungen mit Art "Vollbild": Maximieren heißt dort zurück ins Vollbild
    static FS_SESSIONS: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
    /// Fenster, die nach dem Wegziehen der Leiste gerade an der Maus hängen
    static DETACHING: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
}

fn is_fs_session(h: HWND) -> bool {
    FS_SESSIONS.try_with(|s| s.borrow().contains(&(h as isize))).unwrap_or(false)
}

/// Wird `WM_SYSCOMMAND` mit `wparam` zum Wechsel ins Vollbild? Nur Maximieren (Knopf, Doppelklick
/// auf den Titel, Win+Hoch), nur bei Sitzungen mit Art "Vollbild".
fn maximize_means_fullscreen(wparam: usize, fs_session: bool) -> bool {
    fs_session && (wparam & 0xFFF0) as u32 == SC_MAXIMIZE
}

/// Ereignis für das Sitzungsfenster `h` ablegen (auch aus der Leiste, `fs_bar`).
pub(crate) fn post_event(h: HWND, e: WinEvent) {
    push(h, e);
}

fn push(h: HWND, e: WinEvent) {
    // try_with: beim Abbau des Threads darf die Fensterprozedur nicht panicken (FFI)
    let _ = EVENTS.try_with(|m| {
        if let Some(v) = m.borrow_mut().get_mut(&(h as isize)) {
            v.push(e);
        }
    });
}

/// Innenmaß aus einer Auflösung "BxH", sonst 1280x800.
pub fn client_size(resolution: &str) -> (i32, i32) {
    match crate::proto_rdp::parse_resolution(resolution) {
        Some((w, h)) if w > 0 && h > 0 => (w, h),
        _ => DEFAULT_CLIENT,
    }
}

/// Außenmaß (Innenmaß + Rahmen), auf den Arbeitsbereich `work` (x, y, w, h) begrenzt und mittig
/// darin. Liefert x, y, w, h.
pub fn fit(client: (i32, i32), frame: (i32, i32), work: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let (wx, wy, ww, wh) = work;
    let w = (client.0 + frame.0).min(ww).max(1);
    let h = (client.1 + frame.1).min(wh).max(1);
    (wx + (ww - w) / 2, wy + (wh - h) / 2, w, h)
}

/// Zweiter Durchgang nach dem Anlegen: `AdjustWindowRectEx` rechnet mit der DPI des Systems, das
/// Fenster bekommt aber die seines Monitors. Der echte Rahmen ist Außenmaß `placed` minus
/// gemessenem Innenmaß `measured`; damit wie `fit`. `None`, wenn das Fenster schon passt.
pub fn refit(client: (i32, i32), placed: (i32, i32, i32, i32), measured: (i32, i32), work: (i32, i32, i32, i32)) -> Option<(i32, i32, i32, i32)> {
    let frame = (placed.2 - measured.0, placed.3 - measured.1);
    let r = fit(client, frame, work);
    (r != placed).then_some(r)
}

/// Linke obere Ecke des losgelösten Fensters (Außenmaß `size`) für den Zeiger `cursor`.
pub fn detach_pos(cursor: (i32, i32), size: (i32, i32)) -> (i32, i32) {
    (cursor.0 - size.0 / 2, cursor.1 - 15)
}

/// Ist die primäre Maustaste gerade gedrückt (auch bei getauschten Tasten)?
pub fn primary_button_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
    unsafe {
        let key = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON };
        (GetAsyncKeyState(key as i32) as u16 & 0x8000) != 0
    }
}

/// Monitor (l, t, r, b), auf dem das Fenster `h` (überwiegend) steht.
pub fn monitor_rect(h: Hwnd) -> (i32, i32, i32, i32) {
    unsafe {
        let mon = MonitorFromWindow(h as HWND, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            let r = mi.rcMonitor;
            return (r.left, r.top, r.right, r.bottom);
        }
    }
    let (w, h) = crate::winutil::primary_screen();
    (0, 0, w, h)
}

/// Klasse der eigenen Verbindungsleiste des Steuerelements
const CONTROL_BAR_CLASS: &str = "BBarWindowClass";

/// Die Verbindungsleiste des Steuerelements ausblenden, überall in diesem Prozess (als Kind- oder
/// eigenes Fenster). Trotz `DisplayConnectionBar = false` legt das Steuerelement sie bei jedem
/// Wechsel ins Vollbild an; Remoteject zeigt seine eigene (`fs_bar`). Liefert, wie viele
/// gerade ausgeblendet wurden.
pub fn hide_control_bars() -> usize {
    use windows_sys::Win32::Foundation::BOOL;
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumChildWindows, EnumWindows, GetWindowThreadProcessId};
    unsafe fn check(h: HWND, n: &mut usize) {
        // `IsWindowVisible` hängt an den Vorfahren; das eigene Sichtbar-Flag zählt
        if crate::winutil::is_visible(h as Hwnd) && crate::winutil::window_class(h as Hwnd) == CONTROL_BAR_CLASS {
            ShowWindow(h, SW_HIDE);
            *n += 1;
        }
    }
    unsafe extern "system" fn child(h: HWND, lp: LPARAM) -> BOOL {
        check(h, &mut *(lp as *mut usize));
        1
    }
    unsafe extern "system" fn top(h: HWND, lp: LPARAM) -> BOOL {
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        if pid == std::process::id() {
            check(h, &mut *(lp as *mut usize));
            EnumChildWindows(h, Some(child), lp);
        }
        1
    }
    let mut n = 0usize;
    unsafe { EnumWindows(Some(top), &mut n as *mut usize as LPARAM) };
    n
}

/// Wohin der Fokus des Fensters gehört: Eingabefenster des Steuerelements (wie `RdpAx::focus`),
/// sonst das Steuerelement selbst. `None` ohne Kindfenster.
fn focus_target(hwnd: HWND) -> Option<HWND> {
    let child = unsafe { GetWindow(hwnd, GW_CHILD) };
    if child.is_null() {
        return None;
    }
    Some(crate::winutil::find_descendant(child as Hwnd, "IHWindowClass").map(|h| h as HWND).unwrap_or(child))
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Die Sitzung entscheidet, ob und wie das Fenster endet.
        WM_CLOSE => {
            push(hwnd, WinEvent::Close);
            return 0;
        }
        WM_SYSCOMMAND if wparam as u32 == ID_REDOCK => {
            push(hwnd, WinEvent::Redock);
            return 0;
        }
        // Art "Vollbild": Maximieren schaltet wie bei mstsc zurück ins Vollbild, auf dem Monitor,
        // auf dem das Fenster gerade steht
        WM_SYSCOMMAND if maximize_means_fullscreen(wparam, is_fs_session(hwnd)) => {
            push(hwnd, WinEvent::Maximize);
            return 0;
        }
        // Ende des Verschiebens nach dem Wegziehen der Leiste: wieder Vollbild
        WM_EXITSIZEMOVE => {
            if DETACHING.try_with(|s| s.borrow_mut().remove(&(hwnd as isize))).unwrap_or(false) {
                push(hwnd, WinEvent::Dropped);
            }
        }
        WM_ACTIVATE if (wparam & 0xFFFF) as u32 != WA_INACTIVE => push(hwnd, WinEvent::Activated),
        // Fokus gleich ans Steuerelement weiterreichen, sonst landen Tasten bis zum nächsten
        // `tick` (bis 250 ms) beim Rahmen
        WM_SETFOCUS => {
            if let Some(target) = focus_target(hwnd) {
                SetFocus(target);
                return 0;
            }
        }
        WM_SIZE if wparam as u32 != SIZE_MINIMIZED => {
            // Steuerelement sofort mitziehen: beim Ziehen am Rand läuft die modale Schleife von
            // Windows, `Sessions::tick` kommt erst nach dem Loslassen wieder dran
            let child = GetWindow(hwnd, GW_CHILD);
            if !child.is_null() {
                let (w, h) = ((lparam & 0xFFFF) as i32, ((lparam >> 16) & 0xFFFF) as i32);
                SetWindowPos(child, std::ptr::null_mut(), 0, 0, w.max(1), h.max(1), SWP_NOZORDER | SWP_NOACTIVATE);
            }
            push(hwnd, WinEvent::Resized);
        }
        WM_NCDESTROY => {
            let _ = EVENTS.try_with(|m| m.borrow_mut().remove(&(hwnd as isize)));
            let _ = FS_SESSIONS.try_with(|s| s.borrow_mut().remove(&(hwnd as isize)));
            let _ = DETACHING.try_with(|s| s.borrow_mut().remove(&(hwnd as isize)));
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Fensterklasse einmal je Prozess registrieren.
fn register_class() -> Result<(), String> {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    let ok = *REGISTERED.get_or_init(|| unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let name = wide(CLASS_NAME);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            // Programmsymbol der exe (Ressource 1, build.rs), wie beim Hauptfenster
            hIcon: LoadIconW(hinst, 1 as _),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            // dunkler Grund, bis das Steuerelement angehängt ist
            hbrBackground: GetStockObject(BLACK_BRUSH),
            lpszMenuName: std::ptr::null(),
            lpszClassName: name.as_ptr(),
        };
        RegisterClassW(&wc) != 0
    });
    if ok { Ok(()) } else { Err(t("Fensterklasse für das RDP-Fenster ließ sich nicht registrieren", "The window class for the RDP window could not be registered").into()) }
}

/// Arbeitsbereich (x, y, w, h) des Monitors, auf dem `near` steht.
fn work_area(near: Hwnd) -> (i32, i32, i32, i32) {
    unsafe {
        let mon = MonitorFromWindow(near as HWND, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            let r = mi.rcWork;
            return (r.left, r.top, r.right - r.left, r.bottom - r.top);
        }
        (0, 0, 1920, 1040)
    }
}

pub struct RdpWindow {
    hwnd: Hwnd,
    /// Im eigenen Vollbild: Platz und Größe davor, Leiste
    fs: Option<Fullscreen>,
    /// Leiste angeheftet (bleibt über Wechsel ins und aus dem Vollbild)
    pinned: bool,
    /// War vor dem Vollbild maximiert, wurde aber zum Wegziehen der Leiste normal verlassen: das
    /// nächste Vollbild merkt sich wieder "maximiert" für ein späteres "Wiederherstellen"
    was_maximized: bool,
}

/// Wie das Fenster beim Verlassen des Vollbilds wiederkommt (`showCmd` für `SetWindowPlacement`):
/// unsichtbar bleibt unsichtbar; zum Wegziehen der Leiste immer normal (an der Maus hängt das
/// Fenster in normaler Größe), sonst maximiert, wenn es vorher maximiert war.
fn restore_cmd(visible: bool, saved: u32, for_drag: bool) -> u32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED;
    if !visible {
        SW_HIDE as u32
    } else if saved == SW_SHOWMAXIMIZED as u32 && !for_drag {
        SW_SHOWMAXIMIZED as u32
    } else {
        SW_SHOWNORMAL as u32
    }
}

struct Fullscreen {
    saved: windows_sys::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT,
    bar: Option<crate::fs_bar::Bar>,
}

impl RdpWindow {
    /// Legt das Fenster an: Innenmaß `client`, begrenzt auf den Arbeitsbereich des Monitors von
    /// `near` und dort mittig. Ohne Besitzer, damit es einen eigenen Taskleisteneintrag hat.
    /// `fs_session`: Sitzung mit Art "Vollbild", Maximieren wird zum Ereignis `Maximize`.
    pub fn create(title: &str, client: (i32, i32), near: Hwnd, visible: bool, fs_session: bool) -> Result<RdpWindow, String> {
        register_class()?;
        unsafe {
            let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
            let mut r = RECT { left: 0, top: 0, right: client.0, bottom: client.1 };
            AdjustWindowRectEx(&mut r, style, 0, WS_EX_APPWINDOW);
            let frame = ((r.right - r.left) - client.0, (r.bottom - r.top) - client.1);
            let work = work_area(near);
            let (x, y, w, h) = fit(client, frame, work);
            let hwnd = CreateWindowExW(
                WS_EX_APPWINDOW,
                wide(CLASS_NAME).as_ptr(),
                wide(title).as_ptr(),
                style,
                x,
                y,
                w,
                h,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return Err(t("RDP-Fenster ließ sich nicht anlegen", "The RDP window could not be created").into());
            }
            // Innenmaß nachmessen und das Außenmaß um die Abweichung korrigieren (gemischte DPI)
            let mut cr: RECT = std::mem::zeroed();
            if GetClientRect(hwnd, &mut cr) != 0 {
                if let Some((x, y, w, h)) = refit(client, (x, y, w, h), (cr.right - cr.left, cr.bottom - cr.top), work) {
                    SetWindowPos(hwnd, std::ptr::null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            EVENTS.with(|m| m.borrow_mut().insert(hwnd as isize, Vec::new()));
            if fs_session {
                FS_SESSIONS.with(|s| s.borrow_mut().insert(hwnd as isize));
            }
            // Systemmenü: Trenner und "In Tab zurückholen"
            let menu = GetSystemMenu(hwnd, 0);
            if !menu.is_null() {
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                AppendMenuW(menu, MF_STRING, ID_REDOCK as usize, wide(t("In Tab zurückholen", "Return to tab")).as_ptr());
            }
            if visible {
                ShowWindow(hwnd, SW_SHOWNORMAL);
            }
            Ok(RdpWindow { hwnd: hwnd as Hwnd, fs: None, pinned: true, was_maximized: false })
        }
    }

    pub fn hwnd(&self) -> Hwnd {
        self.hwnd
    }

    /// Innenfläche (0, 0, Breite, Höhe).
    pub fn client_rect(&self) -> (i32, i32, i32, i32) {
        unsafe {
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(self.hwnd as HWND, &mut r);
            (0, 0, r.right - r.left, r.bottom - r.top)
        }
    }

    /// Holt die seit dem letzten Aufruf aufgelaufenen Ereignisse ab.
    pub fn take_events(&self) -> Vec<WinEvent> {
        EVENTS.with(|m| m.borrow_mut().get_mut(&self.hwnd).map(std::mem::take).unwrap_or_default())
    }

    /// Zeigen ohne zu aktivieren und im bisherigen Zustand (maximiert bleibt maximiert), oder
    /// ausblenden.
    pub fn set_visible(&self, v: bool) {
        unsafe {
            ShowWindow(self.hwnd as HWND, if v { SW_SHOWNA } else { SW_HIDE });
        }
    }

    /// Nach vorn holen (aus der Minimierung wiederherstellen). `SetForegroundWindow` kann unter den
    /// Vordergrund-Beschränkungen von Windows still scheitern, dann blinkt nur die Taskleiste.
    pub fn to_front(&self) {
        unsafe {
            // nur aus der Minimierung holen, ein maximiertes Fenster bleibt maximiert
            if IsIconic(self.hwnd as HWND) != 0 {
                ShowWindow(self.hwnd as HWND, SW_RESTORE);
            }
            SetForegroundWindow(self.hwnd as HWND);
        }
    }

    /// Eigenes Vollbild: randlos über den Monitor `rect` (l, t, r, b), `bar`: Leiste mit diesem
    /// Titel. Schon im Vollbild: nur neu setzen (anderer Monitor). Zeigt das Fenster nicht, das
    /// macht die Sitzung (`Sessions::tick`), damit ein gesperrter oder noch leerer Platz unsichtbar
    /// bleibt.
    pub fn enter_fullscreen(&mut self, rect: (i32, i32, i32, i32), bar: Option<&str>) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GetWindowPlacement, IsZoomed, SetWindowLongPtrW, GWL_STYLE, HWND_TOP, SWP_FRAMECHANGED, SW_SHOWMAXIMIZED, WINDOWPLACEMENT, WS_POPUP};
        let h = self.hwnd as HWND;
        unsafe {
            if self.fs.is_none() {
                let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
                wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
                GetWindowPlacement(h, &mut wp);
                // nach dem Wegziehen: normale Lage von jetzt (Monitor, auf dem es losgelassen
                // wurde), aber maximiert wie vor dem ersten Vollbild
                if std::mem::take(&mut self.was_maximized) {
                    wp.showCmd = SW_SHOWMAXIMIZED as u32;
                }
                // maximiert oder minimiert erst zurück in die normale Lage, sonst bleibt der
                // Zustand am randlosen Fenster hängen
                if IsIconic(h) != 0 || IsZoomed(h) != 0 {
                    ShowWindow(h, SW_RESTORE);
                }
                let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
                SetWindowLongPtrW(h, GWL_STYLE, ((style & !WS_OVERLAPPEDWINDOW) | WS_POPUP) as isize);
                self.fs = Some(Fullscreen { saved: wp, bar: None });
            }
            SetWindowPos(h, HWND_TOP, rect.0, rect.1, rect.2 - rect.0, rect.3 - rect.1, SWP_FRAMECHANGED | SWP_NOACTIVATE);
        }
        let pinned = self.pinned;
        if let Some(fs) = &mut self.fs {
            match (bar, &fs.bar) {
                (Some(_), Some(b)) => b.move_to(rect),
                (Some(title), None) => fs.bar = crate::fs_bar::Bar::create(h, title, rect, pinned),
                (None, _) => fs.bar = None,
            }
        }
    }

    /// Eigenes Vollbild verlassen: Rahmen, Platz und Größe wie davor (maximiert bleibt maximiert).
    /// Ein unsichtbares Fenster bleibt unsichtbar.
    pub fn leave_fullscreen(&mut self) {
        self.leave(false);
    }

    /// Vollbild verlassen, weil die Leiste weggezogen wurde: immer in normaler Größe, damit das
    /// Fenster so an der Maus hängt (`start_detach`); war es vorher maximiert, gilt das wieder ab
    /// dem nächsten Vollbild.
    pub fn leave_fullscreen_for_drag(&mut self) {
        self.leave(true);
    }

    fn leave(&mut self, for_drag: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, IsWindowVisible, SetWindowLongPtrW, SetWindowPlacement, GWL_STYLE, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWMAXIMIZED, WS_POPUP};
        let Some(fs) = self.fs.take() else { return };
        if for_drag && fs.saved.showCmd == SW_SHOWMAXIMIZED as u32 {
            self.was_maximized = true;
        }
        if let Some(b) = &fs.bar {
            self.pinned = b.pinned();
        }
        drop(fs.bar);
        let h = self.hwnd as HWND;
        unsafe {
            let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
            SetWindowLongPtrW(h, GWL_STYLE, ((style & !WS_POPUP) | WS_OVERLAPPEDWINDOW) as isize);
            let mut wp = fs.saved;
            wp.showCmd = restore_cmd(IsWindowVisible(h) != 0, wp.showCmd, for_drag);
            SetWindowPlacement(h, &wp);
            SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    pub fn is_fullscreen(&self) -> bool {
        self.fs.is_some()
    }

    /// Tests: Fenster einer Sitzung mit Art "Vollbild" (Maximieren heißt Vollbild)?
    #[cfg(test)]
    pub fn is_fs_session(&self) -> bool {
        is_fs_session(self.hwnd as HWND)
    }

    /// Ist die Leiste angeheftet (die gerade gezeigte, sonst die zuletzt gezeigte)?
    pub fn bar_pinned(&self) -> bool {
        self.fs.as_ref().and_then(|f| f.bar.as_ref()).map(|b| b.pinned()).unwrap_or(self.pinned)
    }

    /// Anheften für die nächste Leiste vorgeben (Sitzung kam aus dem Tab zurück ins Vollbild).
    pub fn set_bar_pinned(&mut self, pinned: bool) {
        self.pinned = pinned;
    }

    /// Nach dem Wegziehen der Leiste: Fenster unter den Zeiger (x, y) setzen und mit der noch
    /// gedrückten Maustaste verschieben lassen wie an der Titelleiste. Das Ende meldet
    /// `WinEvent::Dropped`, oder `finish_detach_if_released`, falls die Taste schon oben ist.
    pub fn start_detach(&self, x: i32, y: i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, PostMessageW, SC_MOVE};
        /// HTCAPTION in den unteren Bits von SC_MOVE: Verschieben mit der Maus, ohne Tastatur
        const SC_DRAGMOVE: usize = SC_MOVE as usize | 2;
        unsafe {
            let h = self.hwnd as HWND;
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            let mut r: RECT = std::mem::zeroed();
            GetWindowRect(h, &mut r);
            let (w, hh) = (r.right - r.left, r.bottom - r.top);
            let (nx, ny) = detach_pos((x, y), (w, hh));
            SetWindowPos(h, std::ptr::null_mut(), nx, ny, w, hh, SWP_NOZORDER | SWP_NOACTIVATE);
            DETACHING.with(|s| s.borrow_mut().insert(self.hwnd));
            // Im Test nie den Vordergrund nehmen und keine Mausschleife starten
            if !cfg!(test) {
                SetForegroundWindow(h);
                // Gepostet: erst nachdem das Steuerelement das Vollbild verlassen hat
                PostMessageW(h, WM_SYSCOMMAND, SC_DRAGMOVE, 0);
            }
        }
    }

    /// Hängt das Fenster noch an der Maus, obwohl die Taste schon oben ist (losgelassen, bevor das
    /// Verschieben anlief)? Dann ist das Loslassen hiermit erledigt: `true`.
    pub fn finish_detach_if_released(&self) -> bool {
        let detaching = DETACHING.with(|s| s.borrow().contains(&self.hwnd));
        if detaching && !primary_button_down() {
            DETACHING.with(|s| s.borrow_mut().remove(&self.hwnd));
            return true;
        }
        false
    }

    #[allow(dead_code)] // "Minimieren" der Verbindungsleiste geht über `winutil::minimize`
    pub fn minimize(&self) {
        unsafe {
            ShowWindow(self.hwnd as HWND, SW_MINIMIZE);
        }
    }
}

impl Drop for RdpWindow {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(self.hwnd as HWND) != 0 {
                DestroyWindow(self.hwnd as HWND);
            }
        }
        let _ = EVENTS.try_with(|m| m.borrow_mut().remove(&self.hwnd));
        let _ = FS_SESSIONS.try_with(|s| s.borrow_mut().remove(&self.hwnd));
        let _ = DETACHING.try_with(|s| s.borrow_mut().remove(&self.hwnd));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, SC_CLOSE};

    #[test]
    fn client_size_parses_or_defaults() {
        assert_eq!(client_size("1920x1080"), (1920, 1080));
        assert_eq!(client_size(""), (1280, 800));
        assert_eq!(client_size("abc"), (1280, 800));
    }

    #[test]
    fn fit_clamps_to_work_area() {
        let work = (0, 0, 1920, 1040);
        let (x, y, w, h) = fit((3840, 2400), (16, 39), work);
        assert!(x >= 0 && y >= 0);
        assert!(x + w <= 1920 && y + h <= 1040);
        assert_eq!((w, h), (1920, 1040));
        // kleines Fenster: Innenmaß + Rahmen, mittig
        let (x, y, w, h) = fit((800, 600), (16, 39), work);
        assert_eq!((w, h), (816, 639));
        assert_eq!((x, y), ((1920 - 816) / 2, (1040 - 639) / 2));
        // Arbeitsbereich mit Versatz (zweiter Monitor)
        let (x, y, _, _) = fit((800, 600), (16, 39), (1920, 0, 1920, 1040));
        assert!(x >= 1920 && y >= 0);
    }

    /// Rahmen nach dem Anlegen dicker als berechnet (Monitor mit anderer DPI): Außenmaß wächst um
    /// die Abweichung, bleibt im Arbeitsbereich und mittig; passt es schon, bleibt alles.
    #[test]
    fn refit_corrects_frame() {
        let work = (0, 0, 1920, 1040);
        let placed = fit((800, 600), (16, 39), work);
        assert_eq!(refit((800, 600), placed, (800, 600), work), None, "passt");
        // echter Rahmen 20x47 statt 16x39: Innenmaß kam 4x8 zu klein heraus
        let (x, y, w, h) = refit((800, 600), placed, (796, 592), work).expect("Korrektur");
        assert_eq!((w, h), (820, 647));
        assert_eq!((x, y), ((1920 - 820) / 2, (1040 - 647) / 2));
        // Rahmen dünner als berechnet: Fenster schrumpft
        let (_, _, w, h) = refit((800, 600), placed, (804, 606), work).expect("Korrektur");
        assert_eq!((w, h), (812, 633));
        // zu groß für den Arbeitsbereich: bleibt begrenzt, auch mit dem echten Rahmen
        let placed = fit((3840, 2400), (16, 39), work);
        let measured = (placed.2 - 20, placed.3 - 47);
        let (x, y, w, h) = refit((3840, 2400), placed, measured, work).unwrap_or(placed);
        assert!(x >= 0 && y >= 0 && x + w <= 1920 && y + h <= 1040);
    }

    /// Art "Vollbild": Maximieren (Knopf, Doppelklick auf den Titel, Win+Hoch) wird zum Ereignis
    /// `Maximize` und maximiert das Fenster nicht. Sonst bleibt Maximieren Maximieren (über
    /// DefWindowProc; nicht geschickt, das zeigte das Fenster).
    #[test]
    fn maximize_means_fullscreen_only_for_fullscreen_sessions() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindowVisible, IsZoomed, SC_MINIMIZE};
        let w = RdpWindow::create("Test - host", (640, 480), 0, false, true).expect("Fenster");
        unsafe {
            SendMessageW(w.hwnd() as _, WM_SYSCOMMAND, SC_MAXIMIZE as usize, 0);
        }
        assert_eq!(w.take_events(), vec![WinEvent::Maximize]);
        let h = w.hwnd() as HWND;
        assert_eq!(unsafe { IsZoomed(h) }, 0, "Vollbild statt maximiertem Fenster");
        assert_eq!(unsafe { IsWindowVisible(h) }, 0, "im Test nie auf dem Desktop");
        // Doppelklick auf den Titel kommt mit HTCAPTION in den unteren Bits
        assert!(maximize_means_fullscreen(SC_MAXIMIZE as usize | 2, true));
        assert!(!maximize_means_fullscreen(SC_MAXIMIZE as usize, false), "Art Fenster: maximieren");
        assert!(!maximize_means_fullscreen(SC_MINIMIZE as usize, true));
        assert!(!maximize_means_fullscreen(ID_REDOCK as usize, true));
        let w = RdpWindow::create("Test - host", (640, 480), 0, false, false).expect("Fenster");
        assert!(!is_fs_session(w.hwnd() as HWND));
    }

    /// Losgelöstes Fenster: waagrecht mittig unter der Maus, Titelleiste auf Höhe des Zeigers.
    #[test]
    fn detached_window_under_cursor() {
        assert_eq!(detach_pos((1000, 100), (1296, 839)), (1000 - 648, 100 - 15));
        // Monitor links neben dem Hauptmonitor (negative Koordinaten)
        assert_eq!(detach_pos((-1280, 40), (1296, 839)), (-1280 - 648, 40 - 15));
    }

    /// Losgelöst, aber die Taste ist schon oben: das Fenster steht unter dem Zeiger, und das
    /// Loslassen gilt als erledigt, genau einmal. Ende des Verschiebens meldet `Dropped`.
    #[test]
    fn detach_finishes_when_button_already_up() {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
        let w = RdpWindow::create("Test - host", (640, 480), 0, false, true).expect("Fenster");
        w.start_detach(400, 300);
        let mut r: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetWindowRect(w.hwnd() as HWND, &mut r) };
        assert_eq!((r.left, r.top), detach_pos((400, 300), (r.right - r.left, r.bottom - r.top)));
        if !primary_button_down() {
            assert!(w.finish_detach_if_released());
            assert!(!w.finish_detach_if_released(), "nur einmal");
        }
        w.start_detach(400, 300);
        unsafe { SendMessageW(w.hwnd() as _, WM_EXITSIZEMOVE, 0, 0) };
        assert_eq!(w.take_events(), vec![WinEvent::Dropped]);
        assert!(!w.finish_detach_if_released(), "schon erledigt");
        unsafe { SendMessageW(w.hwnd() as _, WM_EXITSIZEMOVE, 0, 0) };
        assert!(w.take_events().is_empty(), "normales Verschieben meldet nichts");
    }

    /// Leiste des Steuerelements, ob als Kind des Sitzungsfensters, tiefer verschachtelt oder als
    /// eigenes Fenster: wird ausgeblendet, anderes bleibt stehen. Das eigene Fenster liegt weit
    /// außerhalb jedes Monitors (zu sehen ist nichts).
    #[test]
    fn control_bars_hidden() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GWL_STYLE, WS_CHILD, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE};
        let w = RdpWindow::create("Test - host", (640, 480), 0, false, true).expect("Fenster");
        let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
        let class = wide(CONTROL_BAR_CLASS);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        unsafe { RegisterClassW(&wc) };
        let mk = |ex: u32, style: u32, x: i32, parent: HWND| unsafe { CreateWindowExW(ex, class.as_ptr(), class.as_ptr(), style | WS_VISIBLE, x, x, 1, 1, parent, std::ptr::null_mut(), hinst, std::ptr::null()) };
        let other = unsafe { CreateWindowExW(0, wide("STATIC").as_ptr(), wide("").as_ptr(), WS_CHILD | WS_VISIBLE, 0, 0, 10, 10, w.hwnd() as HWND, std::ptr::null_mut(), hinst, std::ptr::null()) };
        let child = mk(0, WS_CHILD, 0, w.hwnd() as HWND);
        let deep = mk(0, WS_CHILD, 0, other);
        let popup = mk(WS_EX_TOOLWINDOW, WS_POPUP, -32000, w.hwnd() as HWND);
        assert!(!child.is_null() && !deep.is_null() && !popup.is_null() && !other.is_null());
        let flag = |h: HWND| unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32 & WS_VISIBLE != 0;
        hide_control_bars();
        assert!(!flag(child) && !flag(deep) && !flag(popup), "alle Leisten aus");
        assert!(flag(other), "anderes bleibt");
        unsafe { DestroyWindow(popup) };
    }

    /// Eigenes Vollbild: randlos über die ganze Fläche, mit Leiste, die zum Sitzungsfenster gehört
    /// und mit ihm unsichtbar bleibt; zurück mit Rahmen, Größe und ohne Leiste wie vorher. Zweimal
    /// hinein setzt nur neu (anderer Monitor). Angeheftet bleibt über den Wechsel erhalten.
    #[test]
    fn fullscreen_borderless_and_back() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GetWindowRect, IsWindowVisible, GW_OWNER, GWL_STYLE, WS_CAPTION, WS_POPUP};
        let mut w = RdpWindow::create("Test - host", (640, 480), 0, false, true).expect("Fenster");
        let h = w.hwnd() as HWND;
        let outer = || unsafe {
            let mut r: RECT = std::mem::zeroed();
            GetWindowRect(h, &mut r);
            (r.left, r.top, r.right, r.bottom)
        };
        let before = outer();
        assert!(w.bar_pinned(), "angeheftet als Standard");
        w.enter_fullscreen((0, 0, 800, 600), Some("Test"));
        assert!(w.is_fullscreen());
        assert_eq!(w.client_rect(), (0, 0, 800, 600), "ganze Fläche, kein Rahmen");
        let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
        assert!(style & WS_POPUP != 0 && style & WS_CAPTION != WS_CAPTION);
        let bar = w.fs.as_ref().and_then(|f| f.bar.as_ref()).expect("Leiste").hwnd();
        assert_eq!(unsafe { GetWindow(bar, GW_OWNER) }, h, "Leiste gehört zum Sitzungsfenster");
        assert_eq!(unsafe { IsWindowVisible(bar) }, 0, "Sitzungsfenster unsichtbar: Leiste auch");
        assert_eq!(unsafe { IsWindowVisible(h) }, 0, "im Test nie auf dem Desktop");
        w.enter_fullscreen((-900, 0, 0, 700), Some("Test"));
        assert_eq!(w.client_rect(), (0, 0, 900, 700), "neu gesetzt, Monitor links daneben");
        assert_eq!(outer(), (-900, 0, 0, 700));
        assert_eq!(w.fs.as_ref().and_then(|f| f.bar.as_ref()).unwrap().hwnd(), bar, "dieselbe Leiste");
        w.set_bar_pinned(false);
        assert!(w.bar_pinned(), "die gezeigte Leiste zählt");
        w.leave_fullscreen();
        assert!(!w.is_fullscreen());
        assert_eq!(w.client_rect(), (0, 0, 640, 480));
        assert_eq!(outer(), before, "Platz wie vorher");
        let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
        assert_eq!(style & WS_CAPTION, WS_CAPTION, "Rahmen wieder da");
        assert_eq!(unsafe { IsWindow(bar) }, 0, "Leiste weg");
        assert_eq!(unsafe { IsWindowVisible(h) }, 0, "bleibt unsichtbar");
        w.leave_fullscreen();
        assert_eq!(outer(), before, "zweimal heraus ändert nichts");
        // ohne Leiste
        w.enter_fullscreen((0, 0, 800, 600), None);
        assert!(w.fs.as_ref().unwrap().bar.is_none());
    }

    /// War das Fenster vor dem Vollbild maximiert: "Wiederherstellen" bringt es maximiert zurück,
    /// Wegziehen der Leiste aber in normaler Größe (sonst hinge es monitorbreit an der Maus). Der
    /// Maximiert-Zustand gilt ab dem nächsten Vollbild wieder, genau einmal.
    #[test]
    fn drag_leaves_normal_but_keeps_maximized_for_restore() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindowVisible, SW_SHOWMAXIMIZED};
        let max = SW_SHOWMAXIMIZED as u32;
        let normal = SW_SHOWNORMAL as u32;
        assert_eq!(restore_cmd(true, max, false), max, "Wiederherstellen: maximiert");
        assert_eq!(restore_cmd(true, max, true), normal, "Wegziehen: normal");
        assert_eq!(restore_cmd(true, normal, false), normal);
        assert_eq!(restore_cmd(true, normal, true), normal);
        assert_eq!(restore_cmd(false, max, false), SW_HIDE as u32, "unsichtbar bleibt unsichtbar");
        assert_eq!(restore_cmd(false, max, true), SW_HIDE as u32);

        // Ein unsichtbares Fenster lässt sich nicht maximieren, ohne es zu zeigen: der gemerkte
        // Zustand wird deshalb direkt vorgegeben
        let mut w = RdpWindow::create("Test - host", (640, 480), 0, false, true).expect("Fenster");
        w.enter_fullscreen((0, 0, 800, 600), None);
        w.fs.as_mut().unwrap().saved.showCmd = max;
        w.leave_fullscreen_for_drag();
        assert!(w.was_maximized, "Wegziehen merkt sich maximiert");
        w.enter_fullscreen((0, 0, 900, 700), None);
        assert!(!w.was_maximized, "übernommen");
        assert_eq!(w.fs.as_ref().unwrap().saved.showCmd, max, "Wiederherstellen danach: maximiert");
        w.leave_fullscreen();
        assert!(!w.was_maximized);
        w.enter_fullscreen((0, 0, 800, 600), None);
        assert_ne!(w.fs.as_ref().unwrap().saved.showCmd, max, "nur einmal");
        // normal gewesen: Wegziehen merkt nichts
        w.leave_fullscreen_for_drag();
        assert!(!w.was_maximized);
        assert_eq!(unsafe { IsWindowVisible(w.hwnd() as HWND) }, 0, "im Test nie auf dem Desktop");
    }

    /// Ein frisch angelegtes Fenster hat danach genau das verlangte Innenmaß.
    #[test]
    fn create_has_exact_client() {
        let w = RdpWindow::create("Test - host", (777, 555), 0, false, false).expect("Fenster");
        assert_eq!(w.client_rect(), (0, 0, 777, 555));
    }

    /// Fokusziel: das Eingabefenster des Steuerelements, sonst dessen Fenster; ohne Kind keins.
    #[test]
    fn focus_goes_to_control_input() {
        use windows_sys::Win32::UI::WindowsAndMessaging::WS_CHILD;
        let w = RdpWindow::create("Test - host", (640, 480), 0, false, false).expect("Fenster");
        let frame = w.hwnd() as HWND;
        assert_eq!(focus_target(frame), None);
        let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
        let child = unsafe { CreateWindowExW(0, wide("STATIC").as_ptr(), wide("").as_ptr(), WS_CHILD, 0, 0, 10, 10, frame, std::ptr::null_mut(), hinst, std::ptr::null()) };
        assert!(!child.is_null());
        assert_eq!(focus_target(frame), Some(child), "ohne Eingabefenster: das Steuerelement");
        // Eingabefenster tiefer drin, hier eine eigene Klasse dieses Namens
        let class = wide("IHWindowClass");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        unsafe { RegisterClassW(&wc) };
        let input = unsafe { CreateWindowExW(0, class.as_ptr(), wide("").as_ptr(), WS_CHILD, 0, 0, 5, 5, child, std::ptr::null_mut(), hinst, std::ptr::null()) };
        assert!(!input.is_null());
        assert_eq!(focus_target(frame), Some(input));
    }

    /// Größenänderung zieht das Steuerelement (einziges Kindfenster) sofort mit, ohne `tick`.
    #[test]
    fn size_moves_child() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, SIZE_RESTORED, WS_CHILD};
        let w = RdpWindow::create("Test - host", (640, 480), 0, false, false).expect("Fenster");
        let child = unsafe {
            CreateWindowExW(0, wide("STATIC").as_ptr(), wide("").as_ptr(), WS_CHILD, 0, 0, 10, 10, w.hwnd() as HWND, std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null())
        };
        assert!(!child.is_null());
        unsafe {
            SendMessageW(w.hwnd() as _, WM_SIZE, SIZE_RESTORED as usize, ((200 << 16) | 300) as isize);
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(child, &mut r);
            assert_eq!((r.right, r.bottom), (300, 200));
        }
        assert_eq!(w.take_events(), vec![WinEvent::Resized]);
    }

    #[test]
    fn window_events_roundtrip() {
        let w = RdpWindow::create("Test - host", (640, 480), 0, false, false).expect("Fenster");
        let h = w.hwnd();
        assert!(h != 0);
        unsafe {
            SendMessageW(h as _, WM_CLOSE, 0, 0);
            SendMessageW(h as _, WM_SYSCOMMAND, ID_REDOCK as usize, 0);
            assert_ne!(IsWindow(h as _), 0, "WM_CLOSE darf das Fenster nicht zerstören");
        }
        assert_eq!(w.take_events(), vec![WinEvent::Close, WinEvent::Redock]);
        assert!(w.take_events().is_empty());
        let (x, y, cw, ch) = w.client_rect();
        assert_eq!((x, y), (0, 0));
        assert!(cw > 0 && ch > 0);
        // Systembefehl "Schließen" geht über DefWindowProc als WM_CLOSE zurück
        unsafe {
            SendMessageW(h as _, WM_SYSCOMMAND, SC_CLOSE as usize, 0);
        }
        assert_eq!(w.take_events(), vec![WinEvent::Close]);
        assert_ne!(unsafe { IsWindow(h as _) }, 0);
        drop(w);
        unsafe {
            assert_eq!(IsWindow(h as _), 0);
        }
    }
}
