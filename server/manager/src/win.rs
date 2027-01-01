//! Kleinigkeiten um Windows: Rechte, Start mit UAC, Meldung, benannte Ereignisse.

use std::io;

use frameject::winutil::wide;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenEventW, OpenProcessToken, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_SETFOREGROUND, SW_SHOWNORMAL};

/// Handle von Windows, am Ende geschlossen.
pub struct Handle(pub HANDLE);

// SAFETY: ein Handle von Windows gilt im ganzen Prozess.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: das Handle gehört `self` und ist danach weg.
        unsafe { CloseHandle(self.0) };
    }
}

impl Handle {
    /// Wartet auf Prozess oder Ereignis, höchstens `ms`. `false`: die Zeit ist um.
    pub fn wait(&self, ms: u32) -> bool {
        // SAFETY: das Handle lebt.
        unsafe { WaitForSingleObject(self.0, ms) == WAIT_OBJECT_0 }
    }

    pub fn wait_forever(&self) -> bool {
        self.wait(INFINITE)
    }

    pub fn signal(&self) {
        // SAFETY: das Handle ist ein Ereignis und lebt.
        unsafe { SetEvent(self.0) };
    }
}

/// Läuft dieser Prozess mit Adminrechten?
pub fn elevated() -> bool {
    // SAFETY: Puffer und Größe gehören zusammen.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = Handle(token);
        let (mut e, mut n) = (TOKEN_ELEVATION { TokenIsElevated: 0 }, 0);
        GetTokenInformation(token.0, TokenElevation, (&mut e as *mut TOKEN_ELEVATION).cast(), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut n) != 0 && e.TokenIsElevated != 0
    }
}

/// Startet dieses Programm mit `params`, auf Wunsch mit Adminrechten (UAC). `None`: die Rückfrage wurde abgelehnt.
pub fn start_self(params: &str, admin: bool) -> io::Result<Option<Handle>> {
    let exe = std::env::current_exe()?;
    let (verb, file, params) = (wide(if admin { "runas" } else { "open" }), wide(&exe.to_string_lossy()), wide(params));
    let dir = wide(&exe.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default());
    // SAFETY: alle Texte sind abgeschlossen und leben bis zum Ende des Aufrufs, der Fehler gehört zu ihm.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS;
        (info.lpVerb, info.lpFile, info.lpParameters, info.lpDirectory) = (verb.as_ptr(), file.as_ptr(), params.as_ptr(), dir.as_ptr());
        info.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut info) == 0 {
            return match GetLastError() {
                ERROR_CANCELLED => Ok(None),
                e => Err(io::Error::from_raw_os_error(e as i32)),
            };
        }
        Ok((!info.hProcess.is_null()).then_some(Handle(info.hProcess)))
    }
}

pub fn error_box(text: &str) {
    // SAFETY: die Texte sind abgeschlossen und leben bis zum Ende des Aufrufs.
    unsafe { MessageBoxW(std::ptr::null_mut(), wide(text).as_ptr(), wide(crate::app::name()).as_ptr(), MB_ICONERROR | MB_SETFOREGROUND) };
}

/// Legt ein Ereignis an oder öffnet das vorhandene. Setzen dürfen es Administratoren und der Besitzer, darauf warten jeder: das
/// Fenster läuft womöglich unter einem anderen Adminkonto als der Wirt.
pub fn event(name: &str, manual: bool) -> Option<Handle> {
    let sddl = wide("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x100000;;;AU)");
    // SAFETY: Texte und Beschreibung leben bis nach `CreateEventW`, die Beschreibung gibt Windows danach frei.
    unsafe {
        let mut sd = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
            return None;
        }
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        let mut h = CreateEventW(&sa, manual as i32, 0, wide(name).as_ptr());
        LocalFree(sd);
        if h.is_null() {
            // Vorhanden, aber nicht mit allen Rechten
            h = OpenEventW(0x0010_0000, 0, wide(name).as_ptr());
        }
        (!h.is_null()).then_some(Handle(h))
    }
}

/// Öffnet ein vorhandenes Ereignis zum Setzen.
pub fn existing_event(name: &str) -> Option<Handle> {
    // SAFETY: der Name ist abgeschlossen und lebt bis zum Ende des Aufrufs.
    let h = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide(name).as_ptr()) };
    (!h.is_null()).then_some(Handle(h))
}
