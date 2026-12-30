//! Eigene Verbindungsleiste im Vollbild, wie bei mstsc: oben mittig auf dem Monitor, mit
//! Anheften, Name der Sitzung, Minimieren, Wiederherstellen und Schließen. Nicht angeheftet blendet
//! sie sich aus und kommt wieder, wenn die Maus an den oberen Rand fährt. Seitlich verschiebbar;
//! nach unten oder über den Monitor hinaus gezogen löst sich die Sitzung aus dem Vollbild und
//! hängt an der Maus (`WinEvent::Detach`). Das Steuerelement zeigt seine eigene Leiste nicht
//! (`ContainerHandledFullScreen`), deren Ziehen ließ sich von außen nicht steuern. Übernommen aus
//! dem RDP-Tool (Entwurf `2026-12-15-rdp-eigenes-vollbild-design.md`).

use std::time::Duration;

/// Maße bei 100 % (96 dpi)
pub const BAR_W: i32 = 480;
pub const BAR_H: i32 = 30;
pub const BTN_W: i32 = 40;
/// Nicht angeheftet: so lange nach dem letzten Kontakt mit der Maus bleibt die Leiste stehen
pub const HIDE_AFTER: Duration = Duration::from_millis(1500);
/// So weit (Pixel) nach unten gezogen löst sich die Sitzung aus dem Vollbild
pub const PULL_AWAY: i32 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Pin,
    Title,
    Minimize,
    Restore,
    Close,
}

/// Teile der Leiste von links nach rechts mit ihren x-Bereichen `[l, r)` bei Breite `w` und
/// Knopfbreite `b`.
pub fn layout(w: i32, b: i32) -> [(Part, i32, i32); 5] {
    [(Part::Pin, 0, b), (Part::Title, b, w - 3 * b), (Part::Minimize, w - 3 * b, w - 2 * b), (Part::Restore, w - 2 * b, w - b), (Part::Close, w - b, w)]
}

/// Welcher Teil liegt bei `x`?
pub fn hit(x: i32, w: i32, b: i32) -> Option<Part> {
    layout(w, b).iter().find(|(_, l, r)| x >= *l && x < *r).map(|p| p.0)
}

/// Soll die Leiste zu sehen sein? Angeheftet oder beim Ziehen immer; sonst, solange die Maus darauf
/// oder am oberen Rand ist und noch eine Weile danach.
pub fn should_show(pinned: bool, dragging: bool, in_bar: bool, at_top: bool, since_hover: Duration) -> bool {
    pinned || dragging || in_bar || at_top || since_hover < HIDE_AFTER
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragStep {
    /// Leiste seitlich an diese linke Kante schieben
    Slide(i32),
    /// Sitzung aus dem Vollbild lösen
    Detach,
}

/// Ziehen an der Leiste: `start` Zeiger beim Anpacken, `bar_x0` linke Kante der Leiste dann, `now`
/// Zeiger jetzt, `bar_w` Breite, `mon` Monitor (l, t, r, b). Nach unten weggezogen oder über den
/// Monitor hinaus: lösen; sonst seitlich schieben, innerhalb des Monitors.
pub fn drag_step(start: (i32, i32), bar_x0: i32, now: (i32, i32), bar_w: i32, mon: (i32, i32, i32, i32)) -> DragStep {
    let (l, _, r, _) = mon;
    if now.1 - start.1 >= PULL_AWAY || now.0 < l || now.0 >= r {
        return DragStep::Detach;
    }
    DragStep::Slide((bar_x0 + now.0 - start.0).clamp(l, (r - bar_w).max(l)))
}

// ---------------------------------------------------------------------------
// Fenster

use crate::rdp_window::{post_event, WinEvent};
use crate::winutil::wide;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Instant;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, InvalidateRect, SelectObject, SetBkMode, SetTextColor, DT_CENTER, DT_END_ELLIPSIS, DT_SINGLELINE,
    DT_VCENTER, PAINTSTRUCT, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetForegroundWindow, GetWindowRect, IsIconic, IsWindow, IsWindowVisible, KillTimer, LoadCursorW, RegisterClassW, SetTimer,
    SetWindowPos, ShowWindow, IDC_ARROW, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_MINIMIZE, SW_SHOWNOACTIVATE, WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

const CLASS: &str = "RemotejectFsBar";
const TIMER: usize = 1;

struct State {
    owner: HWND,
    title: Vec<u16>,
    pinned: bool,
    /// Monitor (l, t, r, b), auf dem die Leiste steht
    mon: (i32, i32, i32, i32),
    hot: Option<Part>,
    pressed: Option<Part>,
    /// Ziehen: Zeiger beim Anpacken, linke Kante der Leiste dann
    drag: Option<((i32, i32), i32)>,
    last_hover: Instant,
}

thread_local! {
    static BARS: RefCell<HashMap<isize, State>> = RefCell::new(HashMap::new());
}

fn with<R>(h: HWND, f: impl FnOnce(&mut State) -> R) -> Option<R> {
    BARS.try_with(|m| m.borrow_mut().get_mut(&(h as isize)).map(f)).ok().flatten()
}

fn scale(h: HWND) -> f32 {
    let d = unsafe { GetDpiForWindow(h) };
    if d == 0 { 1.0 } else { d as f32 / 96.0 }
}

fn px(v: i32, sc: f32) -> i32 {
    (v as f32 * sc).round() as i32
}

fn cursor() -> (i32, i32) {
    let mut p = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

fn window_rect(h: HWND) -> RECT {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(h, &mut r) };
    r
}

/// Knopfbreite und Breite der Leiste in Pixeln.
fn sizes(h: HWND) -> (i32, i32) {
    let sc = scale(h);
    (px(BTN_W, sc), px(BAR_W, sc))
}

/// Linke obere Ecke und Größe der Leiste: oben mittig auf `mon`.
fn place_on(h: HWND, mon: (i32, i32, i32, i32)) {
    let sc = scale(h);
    let (w, hh) = (px(BAR_W, sc), px(BAR_H, sc));
    let x = mon.0 + ((mon.2 - mon.0) - w) / 2;
    unsafe { SetWindowPos(h, std::ptr::null_mut(), x, mon.1, w, hh, SWP_NOZORDER | SWP_NOACTIVATE) };
}

/// Darf die Leiste überhaupt zu sehen sein? Nur, solange ihr Sitzungsfenster sichtbar und nicht
/// minimiert ist: ausgeblendet (Sperren) nimmt Windows die Leiste nicht mit, und der Zeitgeber
/// holte sie sonst über einem minimierten Fenster zurück.
fn owner_shown(owner: HWND) -> bool {
    unsafe { IsWindowVisible(owner) != 0 && IsIconic(owner) == 0 }
}

fn act(h: HWND, part: Part) {
    let Some((owner, pinned)) = with(h, |s| {
        if part == Part::Pin {
            s.pinned = !s.pinned;
            s.last_hover = Instant::now();
        }
        (s.owner, s.pinned)
    }) else {
        return;
    };
    match part {
        Part::Pin => {
            crate::rdp_ax::debug(&format!("Leiste angeheftet: {pinned}"));
            unsafe { InvalidateRect(h, std::ptr::null(), 0) };
        }
        Part::Minimize => unsafe {
            ShowWindow(owner, SW_MINIMIZE);
        },
        Part::Restore => post_event(owner, WinEvent::LeaveFullscreen),
        Part::Close => post_event(owner, WinEvent::Close),
        Part::Title => {}
    }
}

unsafe fn paint(h: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let dc = BeginPaint(h, &mut ps);
    let Some((title, pinned, hot, pressed)) = with(h, |s| (s.title.clone(), s.pinned, s.hot, s.pressed)) else {
        EndPaint(h, &ps);
        return;
    };
    let r = window_rect(h);
    let (w, hh) = (r.right - r.left, r.bottom - r.top);
    let sc = scale(h);
    let b = px(BTN_W, sc);
    // Farben als 0x00BBGGRR
    let bg = CreateSolidBrush(0x002D2D2D);
    let all = RECT { left: 0, top: 0, right: w, bottom: hh };
    FillRect(dc, &all, bg);
    DeleteObject(bg);
    SetBkMode(dc, TRANSPARENT as _);
    SetTextColor(dc, 0x00FFFFFF);
    let text_font = CreateFontW(-px(12, sc), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
    let icon_font = CreateFontW(-px(10, sc), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe MDL2 Assets").as_ptr());
    for (part, l, rr) in layout(w, b) {
        let mut cell = RECT { left: l, top: 0, right: rr, bottom: hh };
        // Angeheftet: Knopf hinterlegt wie ein gedrückter Schalter
        if part == Part::Pin && pinned && hot != Some(part) && pressed != Some(part) {
            let br = CreateSolidBrush(0x00404040);
            FillRect(dc, &cell, br);
            DeleteObject(br);
        }
        if part != Part::Title && (hot == Some(part) || pressed == Some(part)) {
            let c = if part == Part::Close { 0x001C2BC4 } else if pressed == Some(part) { 0x00606060 } else { 0x004A4A4A };
            let br = CreateSolidBrush(c);
            FillRect(dc, &cell, br);
            DeleteObject(br);
        }
        let (font, txt): (_, Vec<u16>) = match part {
            // Segoe MDL2: Pinned / Pin, ChromeMinimize, ChromeRestore, ChromeClose
            Part::Pin => (icon_font, vec![if pinned { 0xE840 } else { 0xE718 }]),
            Part::Minimize => (icon_font, vec![0xE921]),
            Part::Restore => (icon_font, vec![0xE923]),
            Part::Close => (icon_font, vec![0xE8BB]),
            Part::Title => (text_font, title.clone()),
        };
        let old = SelectObject(dc, font);
        let flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
        let mut t = txt;
        DrawTextW(dc, t.as_mut_ptr(), t.len() as i32, &mut cell, flags);
        SelectObject(dc, old);
    }
    DeleteObject(text_font);
    DeleteObject(icon_font);
    EndPaint(h, &ps);
}

/// Zeitgeber: ein- und ausblenden, Hervorhebung abräumen, wenn die Maus weg ist.
unsafe fn tick(h: HWND) {
    let pt = cursor();
    let r = window_rect(h);
    let in_bar = pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom;
    let Some((owner, pinned, dragging, mon, since, hot)) = with(h, |s| {
        if in_bar {
            s.last_hover = Instant::now();
        }
        (s.owner, s.pinned, s.drag.is_some(), s.mon, s.last_hover.elapsed(), s.hot)
    }) else {
        return;
    };
    if !in_bar && hot.is_some() {
        with(h, |s| s.hot = None);
        InvalidateRect(h, std::ptr::null(), 0);
    }
    let at_top = pt.1 <= mon.1 + 1 && pt.0 >= mon.0 && pt.0 < mon.2;
    let visible = IsWindowVisible(h) != 0;
    let mut show = should_show(pinned, dragging, in_bar, at_top, since) && owner_shown(owner);
    // Nur über der eigenen Sitzung auftauchen, nicht über einem anderen Programm, das gerade vorn ist
    if show && !visible && !pinned && GetForegroundWindow() != owner {
        show = false;
    }
    if show && at_top && !visible {
        with(h, |s| s.last_hover = Instant::now());
    }
    if show != visible {
        ShowWindow(h, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
}

unsafe extern "system" fn bar_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let x = (lp & 0xFFFF) as i16 as i32;
    match msg {
        // Klicks holen den Fokus nicht aus der Sitzung
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_PAINT => {
            paint(h);
            return 0;
        }
        WM_TIMER if wp == TIMER => {
            tick(h);
            return 0;
        }
        WM_LBUTTONDOWN => {
            let (b, w) = sizes(h);
            let part = hit(x, w, b);
            let left = window_rect(h).left;
            with(h, |s| {
                if part == Some(Part::Title) {
                    s.drag = Some((cursor(), left));
                } else {
                    s.pressed = part;
                }
            });
            SetCapture(h);
            InvalidateRect(h, std::ptr::null(), 0);
            return 0;
        }
        WM_MOUSEMOVE => {
            let (b, w) = sizes(h);
            let drag = with(h, |s| s.drag.map(|d| (d, s.mon, s.owner))).flatten();
            if let Some(((start, x0), mon, owner)) = drag {
                if GetCapture() == h {
                    let now = cursor();
                    match drag_step(start, x0, now, w, mon) {
                        DragStep::Slide(nx) => {
                            let top = window_rect(h).top;
                            SetWindowPos(h, std::ptr::null_mut(), nx, top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                        }
                        DragStep::Detach => {
                            crate::rdp_ax::debug(&format!("Leiste weggezogen bei ({}, {})", now.0, now.1));
                            with(h, |s| s.drag = None);
                            ReleaseCapture();
                            post_event(owner, WinEvent::Detach { x: now.0, y: now.1 });
                        }
                    }
                }
                return 0;
            }
            let part = hit(x, w, b).filter(|p| *p != Part::Title);
            if with(h, |s| std::mem::replace(&mut s.hot, part) != part).unwrap_or(false) {
                InvalidateRect(h, std::ptr::null(), 0);
            }
            return 0;
        }
        WM_LBUTTONUP => {
            let (b, w) = sizes(h);
            let pressed = with(h, |s| {
                s.drag = None;
                s.pressed.take()
            })
            .flatten();
            if GetCapture() == h {
                ReleaseCapture();
            }
            InvalidateRect(h, std::ptr::null(), 0);
            if let Some(p) = pressed.filter(|p| hit(x, w, b) == Some(*p)) {
                act(h, p);
            }
            return 0;
        }
        WM_CAPTURECHANGED => {
            with(h, |s| {
                s.drag = None;
                s.pressed = None;
            });
            InvalidateRect(h, std::ptr::null(), 0);
        }
        WM_NCDESTROY => {
            let _ = BARS.try_with(|m| m.borrow_mut().remove(&(h as isize)));
        }
        _ => {}
    }
    DefWindowProcW(h, msg, wp, lp)
}

/// Fensterklasse einmal je Prozess registrieren (Tests legen Leisten in mehreren Threads an).
fn register() -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let name = wide(CLASS);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(bar_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: name.as_ptr(),
        };
        RegisterClassW(&wc) != 0
    })
}

/// Die Leiste einer Sitzung. Gehört zum Sitzungsfenster `owner` (liegt immer darüber, verschwindet
/// beim Minimieren mit), ohne Taskleisteneintrag, nimmt keinen Fokus.
pub struct Bar {
    hwnd: HWND,
}

impl Bar {
    pub fn create(owner: HWND, title: &str, mon: (i32, i32, i32, i32), pinned: bool) -> Option<Bar> {
        if !register() {
            return None;
        }
        unsafe {
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                wide(CLASS).as_ptr(),
                wide(title).as_ptr(),
                WS_POPUP,
                mon.0,
                mon.1,
                BAR_W,
                BAR_H,
                owner,
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            if h.is_null() {
                return None;
            }
            let state = State { owner, title: title.encode_utf16().collect(), pinned, mon, hot: None, pressed: None, drag: None, last_hover: Instant::now() + HIDE_AFTER };
            BARS.with(|m| m.borrow_mut().insert(h as isize, state));
            place_on(h, mon);
            SetTimer(h, TIMER, 100, None);
            // Ist das Sitzungsfenster noch unsichtbar (gerade aus dem Tab gelöst), holt der
            // Zeitgeber die Leiste, sobald es zu sehen ist
            if owner_shown(owner) {
                ShowWindow(h, SW_SHOWNOACTIVATE);
            }
            Some(Bar { hwnd: h })
        }
    }

    /// Auf einen anderen Monitor setzen (oben mittig).
    pub fn move_to(&self, mon: (i32, i32, i32, i32)) {
        with(self.hwnd, |s| s.mon = mon);
        place_on(self.hwnd, mon);
    }

    pub fn pinned(&self) -> bool {
        with(self.hwnd, |s| s.pinned).unwrap_or(true)
    }

    #[cfg(test)]
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(self.hwnd) != 0 {
                KillTimer(self.hwnd, TIMER);
                DestroyWindow(self.hwnd);
            }
        }
        let _ = BARS.try_with(|m| m.borrow_mut().remove(&(self.hwnd as isize)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_pin_left_buttons_right() {
        let l = layout(480, 40);
        assert_eq!(l[0], (Part::Pin, 0, 40));
        assert_eq!(l[1], (Part::Title, 40, 360));
        assert_eq!(l[2], (Part::Minimize, 360, 400));
        assert_eq!(l[3], (Part::Restore, 400, 440));
        assert_eq!(l[4], (Part::Close, 440, 480));
        assert_eq!(hit(10, 480, 40), Some(Part::Pin));
        assert_eq!(hit(200, 480, 40), Some(Part::Title));
        assert_eq!(hit(479, 480, 40), Some(Part::Close));
        assert_eq!(hit(480, 480, 40), None);
        assert_eq!(hit(-1, 480, 40), None);
    }

    #[test]
    fn show_rules() {
        let long = HIDE_AFTER + Duration::from_millis(1);
        assert!(should_show(true, false, false, false, long), "angeheftet");
        assert!(should_show(false, true, false, false, long), "beim Ziehen");
        assert!(should_show(false, false, true, false, long), "Maus auf der Leiste");
        assert!(should_show(false, false, false, true, long), "Maus am oberen Rand");
        assert!(should_show(false, false, false, false, Duration::from_millis(500)), "eben noch berührt");
        assert!(!should_show(false, false, false, false, long), "ausgeblendet");
    }

    #[test]
    fn drag_slides_within_monitor_or_detaches() {
        let mon = (0, 0, 1920, 1080);
        // seitlich: folgt dem Zeiger, bleibt im Monitor
        assert_eq!(drag_step((800, 10), 720, (900, 12), 480, mon), DragStep::Slide(820));
        assert_eq!(drag_step((800, 10), 720, (0, 12), 480, mon), DragStep::Slide(0));
        assert_eq!(drag_step((800, 10), 720, (1919, 12), 480, mon), DragStep::Slide(1440));
        // nach unten weggezogen
        assert_eq!(drag_step((800, 10), 720, (800, 10 + PULL_AWAY), 480, mon), DragStep::Detach);
        assert_eq!(drag_step((800, 10), 720, (800, 10 + PULL_AWAY - 1), 480, mon), DragStep::Slide(720));
        // über den Monitor hinaus (zweiter Monitor links oder rechts)
        assert_eq!(drag_step((800, 10), 720, (-5, 10), 480, mon), DragStep::Detach);
        assert_eq!(drag_step((800, 10), 720, (1920, 10), 480, mon), DragStep::Detach);
        // zweiter Monitor mit Versatz
        assert_eq!(drag_step((2800, 10), 2640, (2700, 10), 480, (1920, 0, 3840, 1080)), DragStep::Slide(2540));
        // Tims Aufbau: 2560x1440 links neben dem Hauptmonitor 3840x1600
        let left = (-2560, 0, 0, 1440);
        assert_eq!(drag_step((-1280, 10), -1520, (-1300, 10), 480, left), DragStep::Slide(-1540));
        assert_eq!(drag_step((-1280, 10), -1520, (0, 10), 480, left), DragStep::Detach, "hinüber auf den Hauptmonitor");
    }

    /// Unsichtbares Sitzungsfenster: die Leiste entsteht, bleibt aber unsichtbar, auch nach dem
    /// Zeitgeber; Wiederherstellen und Schließen landen als Ereignis beim Sitzungsfenster.
    #[test]
    fn bar_follows_hidden_owner_and_posts_events() {
        let w = crate::rdp_window::RdpWindow::create("Test - host", (640, 480), 0, false, true).expect("Fenster");
        let owner = w.hwnd() as HWND;
        let bar = Bar::create(owner, "Server", (0, 0, 1920, 1080), true).expect("Leiste");
        assert_eq!(unsafe { IsWindowVisible(bar.hwnd()) }, 0);
        unsafe { tick(bar.hwnd()) };
        assert_eq!(unsafe { IsWindowVisible(bar.hwnd()) }, 0, "Zeitgeber holt sie nicht über ein unsichtbares Fenster");
        act(bar.hwnd(), Part::Restore);
        act(bar.hwnd(), Part::Close);
        assert_eq!(w.take_events(), vec![WinEvent::LeaveFullscreen, WinEvent::Close]);
        assert!(bar.pinned());
        act(bar.hwnd(), Part::Pin);
        assert!(!bar.pinned(), "Anheften schaltet um");
        let h = bar.hwnd();
        drop(bar);
        assert_eq!(unsafe { IsWindow(h) }, 0);
    }
}
