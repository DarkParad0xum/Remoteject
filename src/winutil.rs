//! Windows-Helfer: Registry, Prozesse, Fenster einbetten, Anmeldedaten für mstsc,
//! Wake-on-LAN, Ping, Fensterfoto. Auf anderen Systemen sind die Funktionen leer.

#![allow(clippy::missing_safety_doc)]

use std::path::{Path, PathBuf};

pub use frameject::winutil::wide;

/// Ordner der ausführbaren Datei (portabel: Daten liegen daneben).
pub fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."))
}

/// Name des portablen Datenordners neben der exe.
const PORTABLE: &str = "data";

/// Ordner der portablen Installation: `data` neben der exe.
pub fn portable_dir() -> PathBuf {
    exe_dir().join(PORTABLE)
}

/// Benennt `from` in `to` um und ersetzt es dabei. Ein Virenscanner oder eine Sicherung hält eine der
/// beiden Dateien manchmal kurz offen (Fehler 5 oder 32): dann eine halbe Sekunde lang weiter versuchen.
pub fn replace_file(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && tries < 10 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            r => return r,
        }
    }
}

/// Ordner der normalen Installation: `%APPDATA%\Remoteject\<Programmordner>`, je Programmordner
/// ein eigener.
pub fn appdata_dir() -> PathBuf {
    let base = std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| exe_dir());
    appdata_in(&base, "Remoteject", &exe_dir())
}

fn appdata_in(base: &Path, program: &str, exe: &Path) -> PathBuf {
    let key: String = exe.display().to_string().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect();
    base.join(program).join(key.trim_matches('_'))
}

/// Daten unter dem früheren Namen (`former`: Ordner und exe): im alten Ordner unter `appdata`, oder im Programmordner
/// gleich daneben. Dorthin sieht nur, wer nach `Remoteject` installiert ist und wo die alte exe weg ist: die MSI
/// installiert in einen neuen Ordner und entfernt die alte Fassung, ihre Daten bleiben liegen.
fn old_data_dir(appdata: &Path, exe: &Path, former: (&str, &str)) -> Option<PathBuf> {
    let mut found = vec![appdata_in(appdata, former.0, exe)];
    if exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Remoteject")) {
        let old = exe.with_file_name(former.0);
        if !old.join(former.1).exists() {
            found.extend([old.join(PORTABLE), appdata_in(appdata, former.0, &old)]);
        }
    }
    found.into_iter().find(|d| is_set_up(d))
}

/// Tests, die `REMOTEJECT_DATA` setzen, laufen nacheinander: die Variable gilt für den ganzen Prozess
#[cfg(test)]
pub static TEST_DATA_DIR: std::sync::Mutex<()> = std::sync::Mutex::new(());

static CHOSEN_DATA_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Nach der Ersteinrichtung den gewählten Ordner festlegen.
pub fn set_data_dir(dir: PathBuf) {
    let _ = CHOSEN_DATA_DIR.set(dir);
}

/// Gibt es schon eine Installation? Portabel, wenn `data` existiert, sonst die normale
/// Installation, wenn dort `databases.json` liegt (`is_set_up`).
pub fn existing_data_dir() -> Option<PathBuf> {
    if let Ok(d) = std::env::var("REMOTEJECT_DATA") {
        return Some(PathBuf::from(d));
    }
    let p = portable_dir();
    if p.is_dir() {
        return Some(p);
    }
    let a = appdata_dir();
    if is_set_up(&a) {
        return Some(a);
    }
    std::env::var("APPDATA").ok().zip(crate::edition::FORMER).and_then(|(base, former)| old_data_dir(Path::new(&base), &exe_dir(), former))
}

/// Ist dieser Ordner eine eingerichtete Installation? Erkennungszeichen ist die Liste der
/// Datenbanken; eine `SqLiteDatabase.db3` einer alten Version allein zählt nicht.
fn is_set_up(dir: &Path) -> bool {
    dir.join(crate::dbreg::FILE).is_file()
}

/// Ordner für Datenbank und Einstellungen.
pub fn data_dir() -> PathBuf {
    if let Some(d) = CHOSEN_DATA_DIR.get() {
        return d.clone();
    }
    existing_data_dir().unwrap_or_else(portable_dir)
}

/// Darf im Programmordner geschrieben werden?
pub fn can_write_exe_dir() -> bool {
    let probe = exe_dir().join(format!(".rdpm-write-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"x").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Voller Pfad zu einem Programm im Systemordner: `Command` sucht sonst zuerst im Ordner der eigenen exe
/// und dann über PATH.
pub(crate) fn system_file(name: &str) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let mut buf = [0u16; 260];
        // SAFETY: Puffer und angegebene Länge passen zusammen
        let n = unsafe { windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n > 0 && n < buf.len() {
            return std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])).join(name);
        }
    }
    std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32").join(name)
}

/// Programm im Windows-Ordner, dem Ordner über dem Systemordner (explorer.exe).
pub(crate) fn windows_file(name: &str) -> std::path::PathBuf {
    // Ohne Namen endet der Pfad auf "\", `components` lässt das weg
    let sys: std::path::PathBuf = system_file("").components().collect();
    sys.parent().unwrap_or(&sys).join(name)
}

pub fn temp_dir() -> PathBuf {
    let d = data_dir().join("Temp");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Dateiversion aus der Versionsressource (FILEVERSION), etwa (0, 77, 0, 0) bei PuTTY 0.77.
/// `None`, wenn die Datei fehlt oder keine Versionsangabe trägt.
#[cfg(windows)]
pub fn file_version(path: &std::path::Path) -> Option<(u16, u16, u16, u16)> {
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO};
    let name = wide(&path.display().to_string());
    // SAFETY: `name` ist nullterminiert; `buf` hat die Größe, die GetFileVersionInfoSizeW nennt,
    // und lebt, solange `info` (zeigt in `buf`) gelesen wird.
    unsafe {
        let mut handle = 0u32;
        let len = GetFileVersionInfoSizeW(name.as_ptr(), &mut handle);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if GetFileVersionInfoW(name.as_ptr(), 0, len, buf.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let root = wide("\\");
        let mut info: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut info_len = 0u32;
        if VerQueryValueW(buf.as_ptr().cast(), root.as_ptr(), &mut info, &mut info_len) == 0
            || info.is_null()
            || (info_len as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let f = &*(info as *const VS_FIXEDFILEINFO);
        if f.dwSignature != 0xFEEF04BD {
            return None;
        }
        Some(((f.dwFileVersionMS >> 16) as u16, f.dwFileVersionMS as u16, (f.dwFileVersionLS >> 16) as u16, f.dwFileVersionLS as u16))
    }
}

#[cfg(not(windows))]
pub fn file_version(_path: &std::path::Path) -> Option<(u16, u16, u16, u16)> {
    None
}

// ---------------------------------------------------------------------------
// Registry

#[cfg(windows)]
pub fn reg_read_string(root_hkcr: bool, subkey: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let root = if root_hkcr { HKEY_CLASSES_ROOT } else { HKEY_CURRENT_USER };
    let mut buf = vec![0u16; 1024];
    let mut size: u32 = (buf.len() * 2) as u32;
    let w = wide(value);
    let vp = if value.is_empty() { std::ptr::null() } else { w.as_ptr() };
    let r = unsafe { RegGetValueW(root, wide(subkey).as_ptr(), vp, RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr() as *mut _, &mut size) };
    if r != 0 {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..len.min(buf.len())]))
}

#[cfg(windows)]
pub fn reg_write_string(subkey: &str, value: &str, data: &str) -> bool {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_SZ};
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegCreateKeyExW(HKEY_CURRENT_USER, wide(subkey).as_ptr(), 0, std::ptr::null(), 0, KEY_WRITE, std::ptr::null(), &mut key, std::ptr::null_mut()) != 0 {
            return false;
        }
        let d = wide(data);
        let w = wide(value);
        let name = if value.is_empty() { std::ptr::null() } else { w.as_ptr() };
        let ok = RegSetValueExW(key, name, 0, REG_SZ, d.as_ptr() as *const u8, (d.len() * 2) as u32) == 0;
        RegCloseKey(key);
        ok
    }
}

#[cfg(not(windows))]
pub fn reg_read_string(_r: bool, _s: &str, _v: &str) -> Option<String> {
    None
}
#[cfg(not(windows))]
pub fn reg_write_string(_s: &str, _v: &str, _d: &str) -> bool {
    false
}

#[cfg(windows)]
pub fn reg_write_dword(subkey: &str, value: &str, data: u32) -> bool {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD};
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegCreateKeyExW(HKEY_CURRENT_USER, wide(subkey).as_ptr(), 0, std::ptr::null(), 0, KEY_WRITE, std::ptr::null(), &mut key, std::ptr::null_mut()) != 0 {
            return false;
        }
        let w = wide(value);
        let ok = RegSetValueExW(key, w.as_ptr(), 0, REG_DWORD, &data as *const u32 as *const u8, 4) == 0;
        RegCloseKey(key);
        ok
    }
}

#[cfg(windows)]
pub fn reg_delete_tree(subkey: &str) {
    use windows_sys::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, wide(subkey).as_ptr());
    }
}

#[cfg(windows)]
pub fn reg_subkeys(subkey: &str) -> Vec<String> {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ};
    let mut out = Vec::new();
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide(subkey).as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return out;
        }
        let mut i = 0;
        loop {
            let mut buf = [0u16; 512];
            let mut len = 512u32;
            if RegEnumKeyExW(key, i, buf.as_mut_ptr(), &mut len, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
            i += 1;
        }
        RegCloseKey(key);
    }
    out
}

#[cfg(not(windows))]
pub fn reg_write_dword(_s: &str, _v: &str, _d: u32) -> bool {
    false
}
#[cfg(not(windows))]
pub fn reg_delete_tree(_s: &str) {}
#[cfg(not(windows))]
pub fn reg_subkeys(_s: &str) -> Vec<String> {
    Vec::new()
}

/// Kennung für `.rdpm` unter HKCU\Software\Classes.
const PROGID: &str = "Remoteject.Connection";

fn class_key(progid: &str, sub: &str) -> String {
    format!("Software\\Classes\\{progid}{sub}")
}

/// Startet `progid` diese exe?
fn opens_with_us(progid: &str) -> bool {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    reg_read_string(false, &class_key(progid, "\\shell\\open\\command"), "").is_some_and(|v| v.to_lowercase().contains(&exe.to_lowercase()))
}

/// Ist `.rdpm` mit dieser exe verknüpft?
pub fn rdpm_association_ok() -> bool {
    opens_with_us(PROGID)
}

/// Verknüpft `.rdpm` für den aktuellen Benutzer (ohne Adminrechte, HKCU\Software\Classes).
pub fn register_rdpm_association() -> bool {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let a = reg_write_string(&class_key(".rdpm", ""), "", PROGID);
    let b = reg_write_string(&class_key(PROGID, ""), "", crate::i18n::t("Remoteject Verbindung", "Remoteject connection"));
    let c = reg_write_string(&class_key(PROGID, "\\DefaultIcon"), "", &format!("\"{exe}\",0"));
    let d = reg_write_string(&class_key(PROGID, "\\shell\\open\\command"), "", &format!("\"{exe}\" --open \"%1\""));
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
        SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null());
    }
    a && b && c && d
}

/// Verknüpfung unter der früheren Kennung auf die heutige umstellen, beim Start des Programms.
pub fn renew_rdpm_association() {
    if let Some(former) = crate::edition::FORMER_PROGID.filter(|p| opens_with_us(p)) {
        if register_rdpm_association() {
            reg_delete_tree(&class_key(former, ""));
        }
    }
}

// ---------------------------------------------------------------------------
// Prozesse

/// Startet ein Programm über ShellExecute (Verb "runas" für Administrator). Gibt die PID zurück.
pub fn shell_execute(file: &str, args: &str, dir: &str, as_admin: bool, show: bool) -> Result<u32, String> {
    shell_execute_idle(file, args, dir, as_admin, show, 0)
}

/// Wie `shell_execute`, wartet danach aber bis zu `idle_ms`, bis das Programm auf Eingaben wartet
/// (WaitForInputIdle). Dann hat es seine Befehlszeile gelesen, etwa eine Kennwortdatei.
#[cfg(windows)]
pub fn shell_execute_idle(file: &str, args: &str, dir: &str, as_admin: bool, show: bool, idle_ms: u32) -> Result<u32, String> {
    use windows_sys::Win32::System::Threading::{GetProcessId, WaitForInputIdle};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};
    let verb = wide(if as_admin { "runas" } else { "open" });
    let f = wide(file);
    let a = wide(args);
    let d = wide(dir);
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = f.as_ptr();
        info.lpParameters = if args.is_empty() { std::ptr::null() } else { a.as_ptr() };
        info.lpDirectory = if dir.is_empty() { std::ptr::null() } else { d.as_ptr() };
        info.nShow = if show { SW_SHOWNORMAL } else { SW_HIDE };
        if ShellExecuteExW(&mut info) == 0 {
            return Err(crate::i18n::tf("Das Programm ließ sich nicht starten ({})", "The program could not be started ({})", &[&std::io::Error::last_os_error().to_string()]));
        }
        let pid = if info.hProcess.is_null() { 0 } else { GetProcessId(info.hProcess) };
        if !info.hProcess.is_null() {
            if idle_ms > 0 {
                WaitForInputIdle(info.hProcess, idle_ms);
            }
            windows_sys::Win32::Foundation::CloseHandle(info.hProcess);
        }
        Ok(pid)
    }
}

#[cfg(not(windows))]
pub fn shell_execute_idle(file: &str, args: &str, dir: &str, _as_admin: bool, _show: bool, _idle_ms: u32) -> Result<u32, String> {
    let mut cmd = std::process::Command::new(file);
    cmd.args(split_args(args));
    if !dir.is_empty() {
        cmd.current_dir(dir);
    }
    cmd.spawn().map(|c| c.id()).map_err(|e| e.to_string())
}

/// Einfaches Aufteilen einer Kommandozeile mit Anführungszeichen.
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for ch in s.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn open_url(url: &str) {
    let _ = shell_execute(url, "", "", false, true);
}

pub fn process_alive(pid: u32) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(h, &mut code) != 0;
        CloseHandle(h);
        ok && code == STILL_ACTIVE as u32
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        false
    }
}

pub fn kill_process(pid: u32) {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, 0);
            CloseHandle(h);
        }
    }
    #[cfg(not(windows))]
    let _ = pid;
}

// ---------------------------------------------------------------------------
// Fenster

pub type Hwnd = isize;

#[cfg(windows)]
mod win {
    use super::*;
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    struct Search {
        pid: u32,
        found: Vec<HWND>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let s = &mut *(lp as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == s.pid && IsWindowVisible(hwnd) != 0 && GetWindow(hwnd, GW_OWNER).is_null() {
            let mut r: RECT = std::mem::zeroed();
            GetWindowRect(hwnd, &mut r);
            if r.right - r.left > 50 && r.bottom - r.top > 50 {
                s.found.push(hwnd);
            }
        }
        1
    }

    /// Hauptfenster eines Prozesses (sichtbar, ohne Besitzer, größer als 50 px).
    pub fn main_window_of(pid: u32) -> Option<Hwnd> {
        let mut s = Search { pid, found: Vec::new() };
        unsafe { EnumWindows(Some(enum_cb), &mut s as *mut Search as LPARAM) };
        s.found.first().map(|h| *h as Hwnd)
    }

    pub fn window_title(h: Hwnd) -> String {
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(h as HWND, buf.as_mut_ptr(), 512) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    pub fn window_class(h: Hwnd) -> String {
        let mut buf = [0u16; 256];
        let n = unsafe { GetClassNameW(h as HWND, buf.as_mut_ptr(), 256) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    /// Erstes Fenster der Klasse `class` unterhalb von `parent`, in jeder Tiefe.
    pub fn find_descendant(parent: Hwnd, class: &str) -> Option<Hwnd> {
        struct Find<'a> {
            class: &'a str,
            found: Option<Hwnd>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
            let f = &mut *(lp as *mut Find);
            if window_class(hwnd as Hwnd) == f.class {
                f.found = Some(hwnd as Hwnd);
                return 0;
            }
            1
        }
        let mut f = Find { class, found: None };
        unsafe { EnumChildWindows(parent as HWND, Some(cb), &mut f as *mut Find as LPARAM) };
        f.found
    }

    /// Hängt ein fremdes Fenster als Kind in `parent` ein und nimmt ihm Rahmen und Titel.
    /// `zoomed`: dazu als maximiert markiert. PuTTY setzt Titel und Rahmen bei jeder
    /// Größenänderung selbst zurück, solange es sich für "wiederhergestellt" hält; maximiert und
    /// ohne Titel gilt es sich als Vollbild und lässt beides weg (gemessen mit PuTTY 0.85). Das
    /// Fenster wird dafür vorher ausgeblendet: an einem sichtbaren fällt das Maximiert sofort wieder
    /// weg. Wieder gezeigt wird es mit dem nächsten `place`.
    pub fn embed(child: Hwnd, parent: Hwnd, zoomed: bool) {
        unsafe {
            let c = child as HWND;
            if zoomed {
                ShowWindow(c, SW_HIDE);
            }
            let style = GetWindowLongPtrW(c, GWL_STYLE) as u32;
            let new_style = (style & !(WS_CAPTION | WS_THICKFRAME | WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX)) | WS_CHILD | if zoomed { WS_MAXIMIZE } else { 0 };
            SetWindowLongPtrW(c, GWL_STYLE, new_style as isize);
            let ex = GetWindowLongPtrW(c, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(c, GWL_EXSTYLE, (ex & !(WS_EX_APPWINDOW | WS_EX_WINDOWEDGE | WS_EX_DLGMODALFRAME)) as isize);
            SetParent(c, parent as HWND);
            SetWindowPos(c, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
        }
    }

    pub fn release(child: Hwnd) {
        unsafe {
            let c = child as HWND;
            SetParent(c, std::ptr::null_mut());
            let style = GetWindowLongPtrW(c, GWL_STYLE) as u32;
            // Ein beim Einbetten gesetztes Maximiert (`embed` mit `zoomed`) fällt wieder weg
            SetWindowLongPtrW(c, GWL_STYLE, ((style & !(WS_CHILD | WS_MAXIMIZE)) | WS_OVERLAPPEDWINDOW) as isize);
            SetWindowPos(c, std::ptr::null_mut(), 100, 100, 1024, 768, SWP_NOZORDER | SWP_FRAMECHANGED | SWP_SHOWWINDOW);
        }
    }

    pub fn place(child: Hwnd, x: i32, y: i32, w: i32, h: i32, visible: bool) {
        unsafe {
            let c = child as HWND;
            let flags = SWP_NOZORDER | SWP_NOACTIVATE | if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
            SetWindowPos(c, std::ptr::null_mut(), x, y, w.max(1), h.max(1), flags);
        }
    }

    pub fn is_window(h: Hwnd) -> bool {
        unsafe { IsWindow(h as HWND) != 0 }
    }

    /// Schneidet `holes` (relativ zum Fenster, physische Pixel) aus dem `w`x`h` großen Fenster
    /// aus: dort sieht man, was das Elternfenster zeichnet. Ohne Löcher wieder das ganze Fenster.
    pub fn set_holes(child: Hwnd, w: i32, h: i32, holes: &[(i32, i32, i32, i32)]) {
        use windows_sys::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, SetWindowRgn, RGN_DIFF};
        unsafe {
            if holes.is_empty() {
                SetWindowRgn(child as HWND, std::ptr::null_mut(), 1);
                return;
            }
            let rgn = CreateRectRgn(0, 0, w.max(1), h.max(1));
            for &(x, y, hw, hh) in holes {
                let hole = CreateRectRgn(x, y, x + hw, y + hh);
                CombineRgn(rgn, rgn, hole, RGN_DIFF);
                DeleteObject(hole as _);
            }
            // Die Region gehört danach dem System
            SetWindowRgn(child as HWND, rgn, 1);
        }
    }

    /// Fenster für Maus und Tastatur sperren oder freigeben (samt Kindfenstern).
    pub fn enable(h: Hwnd, on: bool) {
        unsafe {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(h as HWND, on as i32);
        }
    }

    /// Mauseingaben an `h` lenken, auch über eingebetteten Fenstern (wie ein offenes Windows-Menü).
    pub fn hold_mouse(h: Hwnd) {
        unsafe {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(h as HWND);
        }
    }

    pub fn release_mouse() {
        unsafe {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        }
    }

    /// Trägt das Fenster selbst das Sichtbar-Flag (`WS_VISIBLE`)? Anders als `IsWindowVisible`
    /// ohne die Vorfahren: ein Hauptfenster im Infobereich ändert daran nichts.
    pub fn is_visible(h: Hwnd) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GWL_STYLE, WS_VISIBLE};
        unsafe { (GetWindowLongPtrW(h as HWND, GWL_STYLE) as u32) & WS_VISIBLE != 0 }
    }

    pub fn focus(h: Hwnd) {
        unsafe {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(h as HWND);
        }
    }

    pub fn bring_to_front(h: Hwnd) {
        unsafe {
            ShowWindow(h as HWND, SW_RESTORE);
            SetForegroundWindow(h as HWND);
        }
    }

    pub fn close(h: Hwnd) {
        unsafe {
            PostMessageW(h as HWND, WM_CLOSE, 0, 0);
        }
    }

    pub fn minimize(h: Hwnd) {
        unsafe {
            ShowWindow(h as HWND, SW_MINIMIZE);
        }
    }

    /// Kindfenster in ein anderes Fenster hängen, vorher ausblenden (sonst stünde es kurz an
    /// seiner alten Stelle im neuen Fenster). Stil bleibt `WS_CHILD`.
    pub fn reparent(child: Hwnd, parent: Hwnd) {
        unsafe {
            ShowWindow(child as HWND, SW_HIDE);
            SetParent(child as HWND, parent as HWND);
        }
    }

    pub fn destroy_window(h: Hwnd) {
        unsafe {
            DestroyWindow(h as HWND);
        }
    }

    pub fn client_size(h: Hwnd) -> (i32, i32) {
        unsafe {
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(h as HWND, &mut r);
            (r.right - r.left, r.bottom - r.top)
        }
    }

    pub fn set_title(h: Hwnd, title: &str) {
        unsafe {
            SetWindowTextW(h as HWND, wide(title).as_ptr());
        }
    }

    pub fn flash(h: Hwnd) {
        unsafe {
            FlashWindow(h as HWND, 1);
        }
    }

    /// Fensterinhalt als RGBA (PrintWindow mit PW_RENDERFULLCONTENT).
    pub fn capture(h: Hwnd) -> Option<(u32, u32, Vec<u8>)> {
        use windows_sys::Win32::Graphics::Gdi::*;
        use windows_sys::Win32::Storage::Xps::PrintWindow;
        unsafe {
            let hw = h as HWND;
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(hw, &mut r);
            let (w, hgt) = (r.right - r.left, r.bottom - r.top);
            if w <= 0 || hgt <= 0 {
                return None;
            }
            let hdc = GetDC(hw);
            let mem = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, w, hgt);
            let old = SelectObject(mem, bmp);
            let drawn = PrintWindow(hw, mem, 0x2 | 0x1) != 0;
            // GetDIBits verlangt ein Bild, das in keinem DC mehr ausgewählt ist
            SelectObject(mem, old);
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w;
            bi.bmiHeader.biHeight = -hgt;
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let mut buf = vec![0u8; (w * hgt * 4) as usize];
            let lines = GetDIBits(mem, bmp, 0, hgt as u32, buf.as_mut_ptr() as *mut _, &mut bi, DIB_RGB_COLORS);
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(hw, hdc);
            if !drawn || lines == 0 {
                return None;
            }
            for px in buf.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 255;
            }
            Some((w as u32, hgt as u32, buf))
        }
    }
}

#[cfg(windows)]
pub use win::*;

#[cfg(not(windows))]
mod nowin {
    use super::Hwnd;
    pub fn main_window_of(_pid: u32) -> Option<Hwnd> {
        None
    }
    pub fn window_title(_h: Hwnd) -> String {
        String::new()
    }
    pub fn window_class(_h: Hwnd) -> String {
        String::new()
    }
    pub fn embed(_c: Hwnd, _p: Hwnd, _zoomed: bool) {}
    pub fn release(_c: Hwnd) {}
    pub fn place(_c: Hwnd, _x: i32, _y: i32, _w: i32, _h: i32, _v: bool) {}
    pub fn set_holes(_c: Hwnd, _w: i32, _h: i32, _holes: &[(i32, i32, i32, i32)]) {}
    pub fn hold_mouse(_h: Hwnd) {}
    pub fn enable(_h: Hwnd, _on: bool) {}
    pub fn release_mouse() {}
    pub fn is_window(_h: Hwnd) -> bool {
        false
    }
    pub fn is_visible(_h: Hwnd) -> bool {
        false
    }
    pub fn focus(_h: Hwnd) {}
    pub fn find_descendant(_p: Hwnd, _class: &str) -> Option<Hwnd> {
        None
    }
    pub fn bring_to_front(_h: Hwnd) {}
    pub fn close(_h: Hwnd) {}
    pub fn minimize(_h: Hwnd) {}
    pub fn reparent(_c: Hwnd, _p: Hwnd) {}
    pub fn destroy_window(_h: Hwnd) {}
    pub fn client_size(_h: Hwnd) -> (i32, i32) {
        (0, 0)
    }
    pub fn set_title(_h: Hwnd, _t: &str) {}
    pub fn flash(_h: Hwnd) {}
    pub fn capture(_h: Hwnd) -> Option<(u32, u32, Vec<u8>)> {
        None
    }
}
#[cfg(not(windows))]
pub use nowin::*;

// ---------------------------------------------------------------------------
// Anmeldedaten für den Remotedesktop-Client (TERMSRV/<host>)

/// Anmeldung für mstsc ablegen (nur noch für den mstsc-Ausweg, siehe `rdp_ax::uses_activex`).
/// `false`, wenn es für den Host schon eine gespeicherte Anmeldung gibt: die bleibt unangetastet,
/// statt überschrieben und am Sitzungsende gelöscht zu werden. Dann wird auch nichts aufgeräumt.
#[cfg(windows)]
pub fn cred_write_termsrv(host: &str, user: &str, password: &str) -> bool {
    use windows_sys::Win32::Security::Credentials::{CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_SESSION, CRED_TYPE_DOMAIN_PASSWORD};
    let target = wide(&format!("TERMSRV/{host}"));
    unsafe {
        let mut existing: *mut CREDENTIALW = std::ptr::null_mut();
        if CredReadW(target.as_ptr(), CRED_TYPE_DOMAIN_PASSWORD, 0, &mut existing) != 0 {
            CredFree(existing as _);
            return false;
        }
    }
    let u = wide(user);
    let pw: Vec<u16> = password.encode_utf16().collect();
    unsafe {
        let mut c: CREDENTIALW = std::mem::zeroed();
        c.Type = CRED_TYPE_DOMAIN_PASSWORD;
        c.TargetName = target.as_ptr() as *mut u16;
        c.UserName = u.as_ptr() as *mut u16;
        c.CredentialBlobSize = (pw.len() * 2) as u32;
        c.CredentialBlob = pw.as_ptr() as *mut u8;
        c.Persist = CRED_PERSIST_SESSION;
        CredWriteW(&c, 0) != 0
    }
}

#[cfg(windows)]
pub fn cred_delete_termsrv(host: &str) {
    use windows_sys::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_DOMAIN_PASSWORD};
    let target = wide(&format!("TERMSRV/{host}"));
    unsafe {
        CredDeleteW(target.as_ptr(), CRED_TYPE_DOMAIN_PASSWORD, 0);
    }
}

#[cfg(not(windows))]
pub fn cred_write_termsrv(_h: &str, _u: &str, _p: &str) -> bool {
    false
}
#[cfg(not(windows))]
pub fn cred_delete_termsrv(_h: &str) {}

// ---------------------------------------------------------------------------
// Netzwerk

/// Wake-on-LAN: Magic Packet (6× 0xFF + 16× MAC) per UDP-Broadcast an Port 9 und 7.
pub fn wake_on_lan(mac: &str) -> Result<(), String> {
    let hex: String = mac.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 12 {
        return Err(crate::i18n::t("MAC-Adresse ungültig", "Invalid MAC address").into());
    }
    let bytes: Vec<u8> = (0..6).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap_or(0)).collect();
    let mut packet = vec![0xffu8; 6];
    for _ in 0..16 {
        packet.extend_from_slice(&bytes);
    }
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    // Ein Paket an 255.255.255.255:9
    sock.send_to(&packet, ("255.255.255.255", 9u16)).map_err(|e| e.to_string())?;
    Ok(())
}

/// Erreichbarkeit per ICMP-Ping (Windows: IcmpSendEcho). Gibt die Antwortzeit in ms zurück.
#[cfg(windows)]
pub fn ping(host: &str, timeout_ms: u32, ipv4_only: bool) -> Option<u32> {
    use std::net::ToSocketAddrs;
    use windows_sys::Win32::NetworkManagement::IpHelper::{IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho, ICMP_ECHO_REPLY};
    let addr = (host, 0).to_socket_addrs().ok()?.find(|a| a.is_ipv4() || !ipv4_only)?;
    let std::net::SocketAddr::V4(v4) = addr else {
        // IPv6: auf TCP-Erreichbarkeit ausweichen
        return tcp_probe(host, 3389, timeout_ms).then_some(0);
    };
    unsafe {
        let h = IcmpCreateFile();
        if h.is_null() || h as isize == -1 {
            return None;
        }
        let ip = u32::from_ne_bytes(v4.ip().octets());
        let data = b"RemotejectPing";
        let mut reply = vec![0u8; std::mem::size_of::<ICMP_ECHO_REPLY>() + data.len() + 8];
        let n = IcmpSendEcho(h, ip, data.as_ptr() as *const _, data.len() as u16, std::ptr::null(), reply.as_mut_ptr() as *mut _, reply.len() as u32, timeout_ms);
        IcmpCloseHandle(h);
        if n == 0 {
            return None;
        }
        let r = &*(reply.as_ptr() as *const ICMP_ECHO_REPLY);
        if r.Status == 0 { Some(r.RoundTripTime) } else { None }
    }
}

#[cfg(not(windows))]
pub fn ping(host: &str, timeout_ms: u32, _ipv4_only: bool) -> Option<u32> {
    tcp_probe(host, 22, timeout_ms).then_some(0)
}

pub fn tcp_probe(host: &str, port: u16, timeout_ms: u32) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    let Ok(addrs) = (host, port).to_socket_addrs() else { return false };
    for a in addrs {
        if TcpStream::connect_timeout(&a, std::time::Duration::from_millis(timeout_ms as u64)).is_ok() {
            return true;
        }
    }
    false
}

/// MAC-Adresse eines Hosts im lokalen Netz (ARP, Windows: SendARP).
#[cfg(windows)]
pub fn resolve_mac(host: &str) -> Option<String> {
    use std::net::ToSocketAddrs;
    use windows_sys::Win32::NetworkManagement::IpHelper::SendARP;
    let addr = (host, 0).to_socket_addrs().ok()?.find(|a| a.is_ipv4())?;
    let std::net::SocketAddr::V4(v4) = addr else { return None };
    let ip = u32::from_ne_bytes(v4.ip().octets());
    let mut mac = [0u8; 8];
    let mut len: u32 = 6;
    let r = unsafe { SendARP(ip, 0, mac.as_mut_ptr() as *mut _, &mut len) };
    if r != 0 || len < 6 {
        return None;
    }
    Some(mac[..6].iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"))
}

#[cfg(not(windows))]
pub fn resolve_mac(_host: &str) -> Option<String> {
    None
}

/// Benutzername des angemeldeten Windows-Kontos (DOMÄNE\Name).
pub fn current_user() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    match std::env::var("USERDOMAIN") {
        Ok(d) if !d.is_empty() => format!("{d}\\{user}"),
        _ => user,
    }
}

/// Leerlaufzeit des Benutzers in Sekunden (für "Automatisch sperren").
pub fn idle_seconds() -> u64 {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::SystemInformation::GetTickCount;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        if GetLastInputInfo(&mut li) != 0 {
            return (GetTickCount().wrapping_sub(li.dwTime) / 1000) as u64;
        }
        0
    }
    #[cfg(not(windows))]
    0
}

/// Lokale Laufwerke (C:\, D:\ ...).
pub fn local_drives() -> Vec<String> {
    #[cfg(windows)]
    {
        let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        (0..26).filter(|i| mask & (1 << i) != 0).map(|i| format!("{}:\\", (b'A' + i as u8) as char)).collect()
    }
    #[cfg(not(windows))]
    Vec::new()
}

/// Tasten an ein Fenster senden (für Tastenfolgen). Unterstützt {ENTER}, {TAB}, {ESC},
/// {CTRL+ALT+DEL} (als Ctrl+Alt+End für RDP), ^ = Strg, % = Alt, + = Umschalt, {WAIT:ms}.
#[cfg(windows)]
pub fn send_keys(target: Hwnd, sequence: &str) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    bring_to_front(target);
    focus(target);
    std::thread::sleep(std::time::Duration::from_millis(150));
    let send = |inputs: &[INPUT]| unsafe {
        SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
    };
    let key = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 } },
    };
    let uni = |ch: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: 0, wScan: ch, dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 } },
    };
    let mut mods: Vec<u16> = Vec::new();
    let mut chars = sequence.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '^' => mods.push(VK_CONTROL),
            '%' => mods.push(VK_MENU),
            '+' => mods.push(VK_SHIFT),
            '{' => {
                let mut name = String::new();
                for n in chars.by_ref() {
                    if n == '}' {
                        break;
                    }
                    name.push(n);
                }
                let upper = name.to_uppercase();
                if let Some(ms) = upper.strip_prefix("WAIT:") {
                    std::thread::sleep(std::time::Duration::from_millis(ms.trim().parse().unwrap_or(500)));
                    continue;
                }
                let combo: Vec<u16> = match upper.as_str() {
                    "CTRL+ALT+DEL" | "CTRL+ALT+END" => vec![VK_CONTROL, VK_MENU, VK_END],
                    "ENTER" => vec![VK_RETURN],
                    "TAB" => vec![VK_TAB],
                    "ESC" => vec![VK_ESCAPE],
                    "BACKSPACE" | "BS" => vec![VK_BACK],
                    "DEL" | "DELETE" => vec![VK_DELETE],
                    "UP" => vec![VK_UP],
                    "DOWN" => vec![VK_DOWN],
                    "LEFT" => vec![VK_LEFT],
                    "RIGHT" => vec![VK_RIGHT],
                    "HOME" => vec![VK_HOME],
                    "END" => vec![VK_END],
                    "WIN" => vec![VK_LWIN],
                    "SPACE" => vec![VK_SPACE],
                    "CANCEL" | "BREAK" => vec![VK_CANCEL],
                    s if s.starts_with('F') && s[1..].parse::<u16>().is_ok() => vec![VK_F1 + s[1..].parse::<u16>().unwrap_or(1) - 1],
                    _ => {
                        for ch in name.encode_utf16() {
                            send(&[uni(ch, false), uni(ch, true)]);
                        }
                        continue;
                    }
                };
                let all: Vec<u16> = mods.drain(..).chain(combo).collect();
                let mut ins: Vec<INPUT> = all.iter().map(|v| key(*v, false)).collect();
                ins.extend(all.iter().rev().map(|v| key(*v, true)));
                send(&ins);
            }
            ch => {
                let m: Vec<u16> = mods.drain(..).collect();
                let mut ins: Vec<INPUT> = m.iter().map(|v| key(*v, false)).collect();
                if m.is_empty() {
                    for u in ch.to_string().encode_utf16() {
                        ins.push(uni(u, false));
                        ins.push(uni(u, true));
                    }
                } else {
                    let vk = unsafe { VkKeyScanW(ch as u16) } as u16 & 0xff;
                    ins.push(key(vk, false));
                    ins.push(key(vk, true));
                }
                ins.extend(m.iter().rev().map(|v| key(*v, true)));
                send(&ins);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

#[cfg(not(windows))]
pub fn send_keys(_target: Hwnd, _sequence: &str) {}

/// Text wörtlich tippen (Unicode-SendInput), optional danach Tab/Enter.
#[cfg(windows)]
pub fn type_text(target: Hwnd, parts: &[&str]) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    bring_to_front(target);
    focus(target);
    std::thread::sleep(std::time::Duration::from_millis(200));
    for part in parts {
        let vk = match *part {
            "{TAB}" => Some(VK_TAB),
            "{ENTER}" => Some(VK_RETURN),
            _ => None,
        };
        let mut ins: Vec<INPUT> = Vec::new();
        let mk = |vk: u16, scan: u16, flags: u32| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        };
        if let Some(v) = vk {
            ins.push(mk(v, 0, 0));
            ins.push(mk(v, 0, KEYEVENTF_KEYUP));
        } else {
            for u in part.encode_utf16() {
                ins.push(mk(0, u, KEYEVENTF_UNICODE));
                ins.push(mk(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
        }
        unsafe {
            SendInput(ins.len() as u32, ins.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
}

#[cfg(not(windows))]
pub fn type_text(_target: Hwnd, _parts: &[&str]) {}

/// Zählt mit jeder Änderung der Zwischenablage weiter.
#[cfg(windows)]
pub fn clipboard_seq() -> u32 {
    // SAFETY: ohne Argumente
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

/// Text der Zwischenablage, `None` ohne Text. `Err`: gerade von einem anderen Programm belegt.
#[cfg(windows)]
pub fn clipboard_read() -> Result<Option<String>, ()> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    // SAFETY: zwischen Öffnen und Schließen gehört der Speicher der Zwischenablage, gelesen wird
    // höchstens seine Größe
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err(());
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        let p = if h.is_null() { std::ptr::null() } else { GlobalLock(h) as *const u16 };
        let text = (!p.is_null()).then(|| {
            let all = std::slice::from_raw_parts(p, GlobalSize(h) / 2);
            let text = String::from_utf16_lossy(&all[..all.iter().position(|c| *c == 0).unwrap_or(all.len())]);
            GlobalUnlock(h);
            text
        });
        CloseClipboard();
        Ok(text)
    }
}

/// Text in die Zwischenablage legen.
#[cfg(windows)]
pub fn clipboard_write(text: &str) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    let w = wide(text);
    // SAFETY: der Block ist so groß wie `w`; nach SetClipboardData gehört er Windows, sonst wird er
    // wieder freigegeben
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        let mut ok = false;
        let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
        if !h.is_null() {
            let p = GlobalLock(h) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                GlobalUnlock(h);
                EmptyClipboard();
                ok = !SetClipboardData(CF_UNICODETEXT, h).is_null();
            }
            if !ok {
                GlobalFree(h);
            }
        }
        CloseClipboard();
        ok
    }
}

#[cfg(windows)]
const CF_UNICODETEXT: u32 = 13;
#[cfg(windows)]
const CF_DIB: u32 = 8;

/// Bild für `CF_DIB`: Kopf (BITMAPINFOHEADER) und Zeilen von unten nach oben, BGR mit 24 Bit,
/// jede auf vier Bytes aufgefüllt. Das versteht jedes Programm, Transparenz gibt es hier nicht.
fn dib24(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let row = (w as usize * 3).div_ceil(4) * 4;
    let mut v = Vec::with_capacity(40 + row * h as usize);
    for n in [40, w, h] {
        v.extend_from_slice(&n.to_le_bytes());
    }
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&24u16.to_le_bytes());
    for n in [0, (row * h as usize) as u32, 0, 0, 0, 0] {
        v.extend_from_slice(&n.to_le_bytes());
    }
    for line in rgba.chunks_exact(w as usize * 4).rev() {
        let start = v.len();
        v.extend(line.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]));
        v.resize(start + row, 0);
    }
    v
}

/// Bild (RGBA) in die Zwischenablage legen, als `CF_DIB` und als "PNG" (Browser, Office).
#[cfg(windows)]
pub fn clipboard_write_image(w: u32, h: u32, rgba: &[u8]) -> bool {
    use image::ImageEncoder;
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    if w == 0 || h == 0 || rgba.len() != w as usize * h as usize * 4 {
        return false;
    }
    let mut png = Vec::new();
    let _ = image::codecs::png::PngEncoder::new(&mut png).write_image(rgba, w, h, image::ExtendedColorType::Rgba8);
    let dib = dib24(w, h, rgba);
    // SAFETY: jeder Block ist so groß wie seine Daten; nach SetClipboardData gehört er Windows,
    // sonst wird er wieder freigegeben
    unsafe {
        let put = |format: u32, data: &[u8]| -> bool {
            if format == 0 || data.is_empty() {
                return false;
            }
            let g = GlobalAlloc(GMEM_MOVEABLE, data.len());
            if g.is_null() {
                return false;
            }
            let p = GlobalLock(g) as *mut u8;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                GlobalUnlock(g);
                if !SetClipboardData(format, g).is_null() {
                    return true;
                }
            }
            GlobalFree(g);
            false
        };
        // Ein anderes Programm (Zwischenablageverlauf, RDP) hält sie manchmal kurz offen
        let open = (0..10).any(|i| {
            if i > 0 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            OpenClipboard(std::ptr::null_mut()) != 0
        });
        if !open {
            return false;
        }
        EmptyClipboard();
        let ok = put(CF_DIB, &dib);
        put(RegisterClipboardFormatW(wide("PNG").as_ptr()), &png);
        CloseClipboard();
        ok
    }
}

#[cfg(not(windows))]
pub fn clipboard_write_image(_w: u32, _h: u32, _rgba: &[u8]) -> bool {
    false
}

#[cfg(test)]
mod image_tests {
    /// Kopf, Reihenfolge der Zeilen und Farben, Auffüllen auf vier Bytes; die image-Bibliothek liest
    /// dasselbe Bild wieder heraus, wenn der Dateikopf einer BMP davorsteht.
    #[test]
    fn dib_is_bottom_up_bgr() {
        let rgba = [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255];
        let d = super::dib24(2, 2, &rgba);
        assert_eq!(d.len(), 40 + 2 * 8);
        assert_eq!(&d[..16], &[40, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 1, 0, 24, 0]);
        assert_eq!(&d[40..], &[9, 8, 7, 12, 11, 10, 0, 0, 3, 2, 1, 6, 5, 4, 0, 0]);
    }
}

/// Ordner "Bilder" des Benutzers (Known Folder, folgt einer Umleitung etwa nach OneDrive).
#[cfg(windows)]
pub fn pictures_dir() -> Option<std::path::PathBuf> {
    use windows_sys::Win32::UI::Shell::{FOLDERID_Pictures, SHGetKnownFolderPath};
    let mut p: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: `p` bekommt einen von der Shell belegten String, der mit CoTaskMemFree freigegeben wird.
    unsafe {
        if SHGetKnownFolderPath(&FOLDERID_Pictures, 0, std::ptr::null_mut(), &mut p) != 0 || p.is_null() {
            return None;
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        windows_sys::Win32::System::Com::CoTaskMemFree(p as *const _);
        Some(std::path::PathBuf::from(s))
    }
}

#[cfg(not(windows))]
pub fn pictures_dir() -> Option<std::path::PathBuf> {
    None
}

/// DPI des Monitors, auf dem das Fenster `h` steht; ohne Fenster die des Systems.
#[cfg(windows)]
pub fn window_dpi(h: Hwnd) -> u32 {
    // SAFETY: ein ungültiges Fenster liefert 0
    let d = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(h as _) };
    if d == 0 { system_dpi() } else { d }
}

/// System-DPI (96 = 100 %).
#[cfg(windows)]
pub fn system_dpi() -> u32 {
    // SAFETY: ohne Argumente
    let d = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() };
    if d == 0 { 96 } else { d }
}

#[cfg(not(windows))]
pub fn system_dpi() -> u32 {
    96
}

/// Größe des Primärbildschirms in Pixeln.
#[cfg(windows)]
pub fn primary_screen() -> (i32, i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    // SAFETY: ohne Zeiger
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

#[cfg(not(windows))]
pub fn primary_screen() -> (i32, i32) {
    (1920, 1080)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Neue MSI, alte Daten: gefunden im alten Ordner, aber nie die einer noch vorhandenen alten Fassung.
    #[test]
    fn data_from_before_the_rename_is_found() {
        let base = std::env::temp_dir().join(format!("remoteject-olddata-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (appdata, exe, old) = (base.join("Roaming"), base.join("Programs").join("Remoteject"), base.join("Programs").join("Frueher"));
        let find = |appdata: &Path, exe: &Path| old_data_dir(appdata, exe, ("Frueher", "Frueher.exe"));
        let set_up = |d: &Path| {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join(crate::dbreg::FILE), "{}").unwrap();
        };
        std::fs::create_dir_all(&exe).unwrap();
        assert_eq!(find(&appdata, &exe), None);
        let roaming = appdata_in(&appdata, "Frueher", &old);
        set_up(&roaming);
        assert_eq!(find(&appdata, &exe), Some(roaming.clone()), "system.msi");
        assert_eq!(find(&appdata, &base.join("Programs").join("Kopie")), None, "anderer Ordner");
        set_up(&old.join("data"));
        assert_eq!(find(&appdata, &exe), Some(old.join("data")), "user.msi mit Daten daneben");
        std::fs::write(old.join("Frueher.exe"), "MZ").unwrap();
        assert_eq!(find(&appdata, &exe), None, "alte Fassung noch da");
        // im selben Ordner aktualisiert: der Ordner in %APPDATA% heißt weiter wie bisher
        assert_eq!(find(&appdata, &old), Some(roaming));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Hält jemand eine der Dateien kurz offen, klappt das Ersetzen danach; bleibt sie offen, scheitert es.
    #[cfg(windows)]
    #[test]
    fn replace_file_waits_for_scanner() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("rdpm-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("neu"), dir.join("alt"));
        for held in [&from, &to] {
            std::fs::write(&from, b"neu").unwrap();
            std::fs::write(&to, b"alt").unwrap();
            let f = std::fs::OpenOptions::new().read(true).share_mode(1).open(held).unwrap();
            assert!(std::fs::rename(&from, &to).is_err(), "gehalten: {held:?}");
            let t = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(120));
                drop(f);
            });
            replace_file(&from, &to).unwrap();
            t.join().unwrap();
            assert_eq!(std::fs::read(&to).unwrap(), b"neu");
        }
        std::fs::write(&from, b"x").unwrap();
        let _f = std::fs::OpenOptions::new().read(true).share_mode(1).open(&to).unwrap();
        assert!(replace_file(&from, &to).is_err());
        drop(_f);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Echtes PuTTY im Tab: ohne Maximiert holt es sich Titel und Rahmen bei der ersten
    /// Größenänderung zurück, eingebettet mit `zoomed` bleiben sie weg. Braucht putty.exe
    /// (`REMOTEJECT_PUTTY`, sonst C:\Program Files\PuTTY), legt nur unsichtbare Fenster an, verbindet nur
    /// zu einem stummen Port auf 127.0.0.1: `cargo test --bin Remoteject putty_embedded -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn putty_embedded_stays_without_frame() {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let exe = std::env::var("REMOTEJECT_PUTTY").unwrap_or_else(|_| r"C:\Program Files\PuTTY\putty.exe".into());
        assert!(std::path::Path::new(&exe).is_file(), "kein PuTTY unter {exe}");
        struct Kill(u32);
        impl Drop for Kill {
            fn drop(&mut self) {
                kill_process(self.0);
            }
        }
        let style_of = |h: Hwnd| unsafe { GetWindowLongPtrW(h as HWND, GWL_STYLE) } as u32;
        let framed = |s: u32| s & WS_CAPTION == WS_CAPTION || s & WS_THICKFRAME != 0;
        for zoomed in [false, true] {
            let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = silent.local_addr().unwrap().port();
            let pid = shell_execute_idle(&exe, &format!("-ssh 127.0.0.1 -P {port}"), "", false, false, 5000).unwrap();
            let _kill = Kill(pid);
            // Unsichtbar gestartet: `main_window_of` sucht nur sichtbare
            let class = wide("PuTTY");
            let mut h: HWND = std::ptr::null_mut();
            for _ in 0..50 {
                h = unsafe { FindWindowExW(std::ptr::null_mut(), std::ptr::null_mut(), class.as_ptr(), std::ptr::null()) };
                let mut p = 0u32;
                if !h.is_null() && unsafe { GetWindowThreadProcessId(h, &mut p) } != 0 && p == pid {
                    break;
                }
                h = std::ptr::null_mut();
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            assert!(!h.is_null(), "PuTTY-Fenster");
            let h = h as Hwnd;
            // Wie im echten Start schon normal angezeigt, nur außerhalb des Bildschirms: an einem
            // sichtbaren Fenster fiel das Maximiert sonst gleich wieder weg
            unsafe {
                SetWindowPos(h as HWND, std::ptr::null_mut(), -30000, -30000, 675, 425, SWP_NOZORDER | SWP_NOACTIVATE);
                ShowWindow(h as HWND, SW_SHOWNOACTIVATE);
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
            let host = unsafe { CreateWindowExW(0, wide("STATIC").as_ptr(), std::ptr::null(), 0, -30000, -30000, 800, 600, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) } as Hwnd;
            embed(h, host, zoomed);
            assert!(!framed(style_of(h)), "direkt nach dem Einbetten");
            let mut seen = Vec::new();
            for (w, hh) in [(700, 500), (640, 420), (900, 560)] {
                place(h, 0, 0, w, hh, true);
                std::thread::sleep(std::time::Duration::from_millis(300));
                seen.push(framed(style_of(h)));
            }
            // Tasten: nach dem Ausblenden hat PuTTY den Fokus verloren, `focus` (wie
            // `focus_pending` nach dem Einbetten) gibt ihn zurück
            focus(h);
            let tid = unsafe { GetWindowThreadProcessId(h as HWND, std::ptr::null_mut()) };
            let mut gui: GUITHREADINFO = unsafe { std::mem::zeroed() };
            gui.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            assert!(unsafe { GetGUIThreadInfo(tid, &mut gui) } != 0);
            assert_eq!(gui.hwndFocus as Hwnd, h, "Tastaturfokus im PuTTY-Fenster ({zoomed})");
            destroy_window(host);
            if zoomed {
                assert_eq!(seen, [false; 3], "maximiert eingebettet: ohne Titel und Rahmen");
            } else {
                assert!(seen.iter().any(|f| *f), "Gegenprobe: ohne Maximiert kommt der Rahmen zurück");
            }
        }
    }

    /// Mauszeiger über einem eingebetteten Fenster: das Hauptfenster (hier eins, das wie winit immer
    /// seinen Pfeil setzt) lässt ihn stehen, über der eigenen Fläche setzt es ihn weiter.
    #[cfg(windows)]
    #[test]
    fn child_windows_keep_their_cursor() {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        unsafe extern "system" fn like_winit(h: HWND, msg: u32, wp: usize, lp: isize) -> isize {
            if msg == WM_SETCURSOR && (lp & 0xFFFF) as u32 == HTCLIENT {
                SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW));
                return 0;
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let (main, inner) = (wide("RdpmCursorMain"), wide("RdpmCursorInner"));
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.hInstance = hinst;
            wc.lpfnWndProc = Some(like_winit);
            wc.lpszClassName = main.as_ptr();
            RegisterClassW(&wc);
            wc.lpfnWndProc = Some(DefWindowProcW);
            wc.lpszClassName = inner.as_ptr();
            RegisterClassW(&wc);
            let top = CreateWindowExW(0, main.as_ptr(), main.as_ptr(), WS_OVERLAPPEDWINDOW, 0, 0, 300, 200, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
            let child = CreateWindowExW(0, inner.as_ptr(), inner.as_ptr(), WS_CHILD, 0, 0, 100, 100, top, std::ptr::null_mut(), hinst, std::ptr::null());
            assert!(!top.is_null() && !child.is_null());
            let (arrow, sizing) = (LoadCursorW(std::ptr::null_mut(), IDC_ARROW), LoadCursorW(std::ptr::null_mut(), IDC_SIZENWSE));
            let moved_over = |w: HWND| {
                SetCursor(sizing);
                SendMessageW(w, WM_SETCURSOR, w as usize, (HTCLIENT | (WM_MOUSEMOVE << 16)) as isize);
                GetCursor()
            };
            assert_eq!(moved_over(child), arrow, "Gegenprobe: ohne Behebung gewinnt der Pfeil");
            frameject::winutil::serve_children(top as Hwnd);
            assert_eq!(moved_over(child), sizing, "Doppelpfeil bleibt");
            assert_eq!(moved_over(top), arrow, "eigene Fläche wie bisher");
            DestroyWindow(top);
        }
    }

    /// Eingebettetes fremdes Programm (Kindfenster eines anderen Threads, wie PuTTY): ein Klick
    /// hinein gibt ihm den Tastaturfokus, und nach einem Fensterwechsel bekommt es ihn zurück.
    #[cfg(windows)]
    #[test]
    fn foreign_child_gets_keyboard_focus() {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let (main, inner) = (wide("RdpmFocusMain"), wide("RdpmFocusInner"));
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.hInstance = hinst;
            wc.lpfnWndProc = Some(DefWindowProcW);
            wc.lpszClassName = main.as_ptr();
            RegisterClassW(&wc);
            wc.lpszClassName = inner.as_ptr();
            RegisterClassW(&wc);
            let top = CreateWindowExW(0, main.as_ptr(), main.as_ptr(), WS_OVERLAPPEDWINDOW, -30000, -30000, 300, 200, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
            assert!(!top.is_null());
            // Kindfenster in einem eigenen Thread wie bei einem fremden Programm. Ohne Meldung ans
            // Elternfenster beim Anlegen: dieser Thread wartet dabei auf den Kanal und bearbeitet
            // keine Nachrichten, beide hingen sonst aneinander
            let (tx, rx) = std::sync::mpsc::channel::<(isize, u32)>();
            let topv = top as isize;
            let worker = std::thread::spawn(move || {
                let hinst = GetModuleHandleW(std::ptr::null());
                let inner = wide("RdpmFocusInner");
                let c = CreateWindowExW(WS_EX_NOPARENTNOTIFY, inner.as_ptr(), inner.as_ptr(), WS_CHILD | WS_VISIBLE, 0, 0, 100, 100, topv as HWND, std::ptr::null_mut(), hinst, std::ptr::null());
                tx.send((c as isize, windows_sys::Win32::System::Threading::GetCurrentThreadId())).unwrap();
                let mut m: MSG = std::mem::zeroed();
                while GetMessageW(&mut m, std::ptr::null_mut(), 0, 0) > 0 {
                    DispatchMessageW(&m);
                }
            });
            let (child, tid) = rx.recv().unwrap();
            let child = child as HWND;
            assert!(!child.is_null());
            let focus = || {
                let mut g: GUITHREADINFO = std::mem::zeroed();
                g.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
                GetGUIThreadInfo(tid, &mut g);
                g.hwndFocus
            };
            let click = |x: isize, y: isize| SendMessageW(top, WM_PARENTNOTIFY, WM_LBUTTONDOWN as usize, x | (y << 16));
            SetFocus(top);
            assert_eq!(focus(), top);
            click(10, 10);
            assert_eq!(focus(), top, "Gegenprobe: ohne Unterklasse bleibt der Fokus im Hauptfenster");
            frameject::winutil::serve_children(top as Hwnd);
            click(200, 150);
            assert_eq!(focus(), top, "Klick neben das Kindfenster ändert nichts");
            click(10, 10);
            assert_eq!(focus(), child, "Klick ins Kindfenster gibt ihm den Fokus");
            // Fensterwechsel: weg (merkt sich das Kindfenster), Windows legt den Fokus beim
            // Aktivieren auf das Hauptfenster, er kommt zurück
            SendMessageW(top, WM_ACTIVATE, WA_INACTIVE as usize, 0);
            SetFocus(top);
            SendMessageW(top, WM_ACTIVATE, WA_ACTIVE as usize, 0);
            assert_eq!(focus(), child, "nach dem Fensterwechsel wieder im Kindfenster");
            // Hatte das Hauptfenster selbst den Fokus, bleibt er dort
            SetFocus(top);
            SendMessageW(top, WM_ACTIVATE, WA_INACTIVE as usize, 0);
            SendMessageW(top, WM_ACTIVATE, WA_ACTIVE as usize, 0);
            assert_eq!(focus(), top, "eigener Fokus bleibt");
            PostThreadMessageW(tid, WM_QUIT, 0, 0);
            worker.join().unwrap();
            DestroyWindow(top);
        }
    }

    /// Eingerichtet ist ein Ordner mit `databases.json`; eine alte `SqLiteDatabase.db3` allein zählt nicht.
    #[test]
    fn appdata_marker_is_registry() {
        let dir = std::env::temp_dir().join(format!("rdpm-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (neu, alt) = (dir.join("neu"), dir.join("alt"));
        std::fs::create_dir_all(&neu).unwrap();
        std::fs::create_dir_all(&alt).unwrap();
        std::fs::write(neu.join(crate::dbreg::FILE), b"{}").unwrap();
        std::fs::write(alt.join("SqLiteDatabase.db3"), b"").unwrap();
        assert!(is_set_up(&neu), "databases.json");
        assert!(!is_set_up(&alt), "nur SqLiteDatabase.db3");
        assert!(!is_set_up(&dir.join("fehlt")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dateiversion aus der Versionsressource; ohne Datei oder Ressource `None`.
    #[cfg(windows)]
    #[test]
    fn file_version_reads_resource() {
        let sys = std::path::PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32");
        let v = file_version(&sys.join("kernel32.dll")).expect("kernel32.dll trägt eine Version");
        assert!(v.0 >= 6, "{v:?}");
        assert_eq!(file_version(&sys.join("rdpm-gibt-es-nicht.exe")), None);
        let plain = std::env::temp_dir().join(format!("rdpm-version-{}.txt", std::process::id()));
        std::fs::write(&plain, b"kein PE").unwrap();
        assert_eq!(file_version(&plain), None);
        let _ = std::fs::remove_file(&plain);
    }
}
