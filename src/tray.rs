//! Symbol im Infobereich (Einstellungen > Allgemein).
//! Eigenes, unsichtbares Fenster in einem Thread; Menü "Verstecken"/"Anzeigen",
//! "Beenden"; Doppelklick schaltet die Sichtbarkeit um.

use crate::winutil::Hwnd;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

static MAIN: AtomicIsize = AtomicIsize::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);
static TRAY_WND: AtomicIsize = AtomicIsize::new(0);

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// Symbol des Hauptfensters und die Nachricht "Taskleiste neu angelegt" von Windows
    static ICON: AtomicIsize = AtomicIsize::new(0);
    static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

    const WM_TRAY: u32 = WM_APP + 77;
    const ID_TOGGLE: usize = 1;
    const ID_QUIT: usize = 2;

    fn main_hwnd() -> HWND {
        MAIN.load(Ordering::Relaxed) as HWND
    }

    pub fn toggle_main() {
        let h = main_hwnd();
        unsafe {
            if IsWindowVisible(h) != 0 && IsIconic(h) == 0 {
                ShowWindow(h, SW_HIDE);
            } else {
                show(h);
            }
        }
    }

    /// "Anzeigen": zeigen, aus der Minimierung holen, aktivieren. SW_RESTORE nur bei
    /// minimiertem Fenster, sonst verliert ein maximiertes Fenster seine Größe.
    unsafe fn show(h: HWND) {
        ShowWindow(h, SW_SHOW);
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        SetForegroundWindow(h);
    }

    /// Hauptfenster `h` wie mit "Anzeigen" holen, falls es versteckt ist (in den Infobereich
    /// minimiert). `false`: war nicht versteckt, nichts getan.
    pub fn show_if_hidden(h: Hwnd) -> bool {
        unsafe {
            if IsWindowVisible(h as HWND) != 0 {
                return false;
            }
            show(h as HWND);
        }
        true
    }

    /// Symbol in den Infobereich legen (`NIM_ADD`) oder daraus entfernen (`NIM_DELETE`).
    unsafe fn notify(hwnd: HWND, action: NOTIFY_ICON_MESSAGE) {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = ICON.load(Ordering::Relaxed) as HICON;
        let tip = crate::winutil::wide("Remoteject");
        for (i, c) in tip.iter().enumerate().take(127) {
            nid.szTip[i] = *c;
        }
        Shell_NotifyIconW(action, &nid);
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_TRAY {
            let ev = (lp & 0xffff) as u32;
            if ev == WM_LBUTTONDBLCLK {
                toggle_main();
            } else if ev == WM_RBUTTONUP {
                let menu = CreatePopupMenu();
                let visible = IsWindowVisible(main_hwnd()) != 0 && IsIconic(main_hwnd()) == 0;
                let toggle = crate::winutil::wide(if visible { crate::i18n::t("Verstecken", "Hide") } else { crate::i18n::t("Anzeigen", "Show") });
                let quit = crate::winutil::wide(crate::i18n::t("Beenden", "Exit"));
                AppendMenuW(menu, MF_STRING, ID_TOGGLE, toggle.as_ptr());
                AppendMenuW(menu, MF_STRING, ID_QUIT, quit.as_ptr());
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, std::ptr::null());
                DestroyMenu(menu);
                match cmd as usize {
                    ID_TOGGLE => toggle_main(),
                    // Wie das Schließen des Fensters, samt Rückfrage, dafür muss es zu sehen sein
                    ID_QUIT => {
                        let h = main_hwnd();
                        show(h);
                        PostMessageW(h, WM_CLOSE, 0, 0);
                    }
                    _ => {}
                }
            }
            return 0;
        }
        // Der Explorer ist neu gestartet, das Symbol war mit ihm weg
        if msg != 0 && msg == TASKBAR_CREATED.load(Ordering::Relaxed) {
            notify(hwnd, NIM_ADD);
            return 0;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }

    pub fn start(main: Hwnd) {
        MAIN.store(main, Ordering::Relaxed);
        if RUNNING.swap(true, Ordering::Relaxed) {
            return;
        }
        std::thread::spawn(|| unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let class = crate::winutil::wide("RemotejectTray");
            let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
            RegisterClassW(&wc);
            // Kein reines Nachrichtenfenster (`HWND_MESSAGE`): die bekommen Rundrufe wie
            // "TaskbarCreated" nicht. Gezeigt wird es nie
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
            TRAY_WND.store(hwnd as isize, Ordering::Relaxed);
            let created = RegisterWindowMessageW(crate::winutil::wide("TaskbarCreated").as_ptr());
            TASKBAR_CREATED.store(created, Ordering::Relaxed);
            // Als Administrator gestartet käme der Rundruf des Explorers sonst nicht an
            ChangeWindowMessageFilterEx(hwnd, created, MSGFLT_ALLOW, std::ptr::null_mut());
            // Programmsymbol des Hauptfensters übernehmen
            let mut icon = SendMessageW(main_hwnd(), WM_GETICON, ICON_SMALL as usize, 0) as HICON;
            if icon.is_null() {
                icon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
            }
            ICON.store(icon as isize, Ordering::Relaxed);
            notify(hwnd, NIM_ADD);
            let mut msg: MSG = std::mem::zeroed();
            while RUNNING.load(Ordering::Relaxed) && GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            notify(hwnd, NIM_DELETE);
            DestroyWindow(hwnd);
            TRAY_WND.store(0, Ordering::Relaxed);
        });
    }

    pub fn stop() {
        if RUNNING.swap(false, Ordering::Relaxed) {
            let h = TRAY_WND.load(Ordering::Relaxed);
            if h != 0 {
                unsafe {
                    PostMessageW(h as HWND, WM_NULL, 0, 0);
                }
            }
        }
    }

    /// "In Systray minimieren": das minimierte Hauptfenster verstecken. Fragt Windows selbst, der
    /// Stand von egui stammt vom Anfang des Bildes und versteckte ein eben geholtes Fenster wieder.
    pub fn hide_if_minimized() {
        unsafe {
            let h = main_hwnd();
            if IsIconic(h) != 0 && IsWindowVisible(h) != 0 {
                ShowWindow(h, SW_HIDE);
            }
        }
    }
}

#[cfg(windows)]
pub use imp::{hide_if_minimized, show_if_hidden, start, stop};

#[cfg(not(windows))]
pub fn start(_main: Hwnd) {}
#[cfg(not(windows))]
pub fn show_if_hidden(_h: Hwnd) -> bool {
    false
}
#[cfg(not(windows))]
pub fn stop() {}
#[cfg(not(windows))]
pub fn hide_if_minimized() {}

pub fn running() -> bool {
    RUNNING.load(Ordering::Relaxed)
}
