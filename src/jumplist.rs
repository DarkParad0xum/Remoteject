//! .rdpm-Dateien (eine Verbindungs-GUID je Zeile), Windows-Sprungliste, Weitergabe an laufende Instanz.
//!
//! Sprungliste: COM ohne zusätzliche windows-sys-Features, die nötigen Funktionen und
//! Schnittstellen (ICustomDestinationList, IObjectCollection, IShellLinkW, IPropertyStore)
//! sind hier von Hand deklariert und werden über ihre vtables aufgerufen.
//! Eine Instanz: benannter Mutex je Datenordner, eine zweite Instanz schickt ihre Aufträge
//! über eine Named Pipe an die erste.

use crate::app::App;
use crate::i18n::t;
use std::path::{Path, PathBuf};

pub fn read_rdpm(path: &str) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|s| s.lines().map(|l| l.trim().trim_matches(['{', '}']).to_string()).filter(|l| l.len() >= 32).collect())
        .unwrap_or_default()
}

/// Schreibt eine .rdpm-Datei (eine GUID je Zeile, CRLF).
pub fn write_rdpm(path: impl AsRef<Path>, ids: &[String]) -> std::io::Result<()> {
    let path = path.as_ref();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut s = ids.iter().map(|i| i.trim()).filter(|i| !i.is_empty()).collect::<Vec<_>>().join("\r\n");
    s.push_str("\r\n");
    std::fs::write(path, s)
}

pub fn safe_file_name(name: &str, fallback: &str) -> String {
    let s: String = name.chars().map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c }).collect();
    let s = s.trim().trim_end_matches('.').to_string();
    if s.is_empty() {
        fallback.to_string()
    } else {
        s
    }
}

/// Verbindungen der Sprungliste (ID, Name), nach Namen: "Jumplist anzeigen", nicht gelöscht, nur
/// sichtbare (Verbindungen in Ordnern ohne Ring fehlen in `app.conns`).
pub fn wanted(app: &App) -> Vec<(String, String)> {
    let mut wanted: Vec<(String, String)> = app.conns.iter().filter(|c| c.jumplist && !c.deleted).map(|c| (c.id.clone(), c.name.clone())).collect();
    wanted.sort_by(|a, b| crate::app::natural_cmp(&a.1, &b.1));
    wanted
}

/// Sprungliste neu aufbauen (Verbindungen mit "Jumplist anzeigen"). Beim Start, beim Umschalten und
/// nach `App::reload_all`, wenn sich die Einträge geändert haben (`App::jump_shown`).
/// Pflegt `<Datenordner>\jumpList\<Id>\<Name>.rdpm` und die Liste in der Taskleiste.
pub fn update(app: &mut App) {
    if app.screenshot.is_some() {
        return;
    }
    let base = crate::winutil::data_dir().join("jumpList");
    let wanted = wanted(app);
    app.jump_shown = Some(wanted.clone());

    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for (id, name) in &wanted {
        let dir = base.join(id);
        let file = dir.join(format!("{}.rdpm", safe_file_name(name, id)));
        // alte Dateien (umbenannte Verbindung) entfernen
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                if e.path() != file {
                    let _ = if e.path().is_dir() { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) };
                }
            }
        }
        if write_rdpm(&file, std::slice::from_ref(id)).is_ok() {
            entries.push((name.clone(), file));
        } else {
            app.log("Warn", &format!("Jumplist: {}", file.display()), "JumpList");
        }
    }
    // Ordner nicht mehr gewünschter Verbindungen löschen
    if let Ok(rd) = std::fs::read_dir(&base) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !wanted.iter().any(|(id, _)| id.eq_ignore_ascii_case(&n)) {
                let _ = if e.path().is_dir() { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) };
            }
        }
    }

    let tasks: Vec<(String, String)> = vec![
        (t("Neue Verbindung", "New connection").to_string(), "/ShowNewConnectionDialog".to_string()),
        (t("Neuer Ordner", "New folder").to_string(), "/ShowNewFolderDialog".to_string()),
        (t("Gruppeneinstellungen", "Group settings").to_string(), "/ShowGroupSettings".to_string()),
        (t("Gruppenanmeldedaten", "Group credentials").to_string(), "/ShowGroupCredentials".to_string()),
        (t("Anwendung sperren", "Lock application").to_string(), "/LockApplication".to_string()),
    ];
    let category = t("Verbindungen", "Connections").to_string();
    #[cfg(windows)]
    {
        let items: Vec<(String, String)> = entries.into_iter().map(|(n, f)| (n, format!("--open \"{}\"", f.display()))).collect();
        std::thread::spawn(move || {
            // nacheinander, falls mehrere Aktualisierungen schnell folgen
            static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _g = LOCK.lock();
            if let Err(hr) = com::build_jump_list(&category, &items, &tasks) {
                if std::env::var_os("REMOTEJECT_DEBUG").is_some() {
                    eprintln!("Jumplist: HRESULT 0x{:08X}", hr as u32);
                }
            }
        });
    }
    #[cfg(not(windows))]
    {
        let _ = (entries, tasks, category);
    }
}

/// Aufgaben aus der Sprungliste: ShowNewConnectionDialog, ShowNewFolderDialog, ShowGroupSettings, ShowGroupCredentials, LockApplication.
pub fn run_task(app: &mut App, task: &str) {
    match task.trim().trim_start_matches('/').to_ascii_lowercase().as_str() {
        "shownewconnectiondialog" => crate::dialogs::conn_edit::open_new(app, crate::model::ROOT_FOLDER, None),
        "shownewfolderdialog" => crate::dialogs::folder_edit::open_new(app, crate::model::ROOT_FOLDER),
        "showgroupsettings" => crate::dialogs::settings_groups::open(app),
        "showgroupcredentials" => crate::dialogs::credentials::open(app),
        "lockapplication" => app.lock(),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Eine Instanz

/// Kennung je Datenordner (FNV-1a über den Pfad, klein geschrieben).
fn instance_key() -> String {
    let dir = crate::winutil::data_dir().display().to_string().to_lowercase();
    let mut h: u64 = 0xcbf29ce484222325;
    for b in dir.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

#[cfg(windows)]
fn pipe_name() -> String {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    let mut session = 0u32;
    unsafe {
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session);
    }
    format!(r"\\.\pipe\Remoteject_{}_{}", instance_key(), session)
}

fn parse_message(s: &str) -> (Vec<String>, Option<String>) {
    let (ids, task) = s.split_once('|').unwrap_or((s, ""));
    let ids = ids.split(';').map(|x| x.trim().trim_matches(['{', '}']).to_string()).filter(|x| x.len() >= 32).collect();
    let task = task.trim().trim_start_matches('/').trim();
    (ids, if task.is_empty() { None } else { Some(task.to_string()) })
}

#[cfg(windows)]
static MUTEX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn CreateNamedPipeW(name: *const u16, open_mode: u32, pipe_mode: u32, max_instances: u32, out_size: u32, in_size: u32, timeout: u32, sa: *const core::ffi::c_void) -> *mut core::ffi::c_void;
    fn ConnectNamedPipe(pipe: *mut core::ffi::c_void, overlapped: *mut core::ffi::c_void) -> i32;
    fn DisconnectNamedPipe(pipe: *mut core::ffi::c_void) -> i32;
    fn WaitNamedPipeW(name: *const u16, timeout: u32) -> i32;
    fn GetNamedPipeServerProcessId(pipe: *mut core::ffi::c_void, pid: *mut u32) -> i32;
}

/// Läuft schon eine Instanz, die Aufträge dorthin geben und `true` liefern.
/// Sonst gehört der Mutex ab jetzt dieser Instanz (bis Prozessende).
#[cfg(windows)]
pub fn forward_to_running(ids: &[String], task: Option<&str>) -> bool {
    use std::io::Write;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

    let name = crate::winutil::wide(&format!("Local\\RemotejectUnique_{}", instance_key()));
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        let err = GetLastError();
        if h.is_null() {
            return false;
        }
        if err != ERROR_ALREADY_EXISTS {
            MUTEX.store(h as usize, std::sync::atomic::Ordering::SeqCst);
            return false;
        }
        CloseHandle(h);
    }
    let msg = format!("{}|{}", ids.join(";"), task.unwrap_or(""));
    let pipe = pipe_name();
    let wpipe = crate::winutil::wide(&pipe);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match std::fs::OpenOptions::new().write(true).open(&pipe) {
            Ok(mut f) => {
                // der ersten Instanz erlauben, ihr Fenster nach vorne zu holen
                let mut pid = 0u32;
                unsafe {
                    if GetNamedPipeServerProcessId(f.as_raw_handle() as _, &mut pid) != 0 && pid != 0 {
                        AllowSetForegroundWindow(pid);
                    }
                }
                return f.write_all(msg.as_bytes()).and_then(|_| f.flush()).is_ok();
            }
            // ERROR_PIPE_BUSY
            Err(e) if e.raw_os_error() == Some(231) => unsafe {
                WaitNamedPipeW(wpipe.as_ptr(), 1000);
            },
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(150)),
        }
        if std::time::Instant::now() > deadline {
            return false;
        }
    }
}

#[cfg(not(windows))]
pub fn forward_to_running(_ids: &[String], _task: Option<&str>) -> bool {
    false
}

/// Den Mutex der Einzelinstanz übernehmen, ohne weiterzureichen, auch wenn ihn eine andere
/// Instanz noch hält (nach einem Update die alte, die gerade endet). Der Handle bleibt bis zum
/// Prozessende offen; spätere Aufrufe finden dann diese Instanz.
#[cfg(windows)]
pub fn claim_instance() {
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name = crate::winutil::wide(&format!("Local\\RemotejectUnique_{}", instance_key()));
    let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if !h.is_null() {
        MUTEX.store(h as usize, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(not(windows))]
pub fn claim_instance() {}

/// Empfängt Aufträge weiterer Instanzen: (Verbindungs-Ids, Aufgabe ohne "/").
/// Eine leere Nachricht heißt nur "Fenster nach vorne holen".
pub fn start_listener(ctx: egui::Context) -> std::sync::mpsc::Receiver<(Vec<String>, Option<String>)> {
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(windows)]
    {
        let _ = std::thread::Builder::new().name("rdpm-pipe".into()).spawn(move || listen(tx, ctx));
    }
    #[cfg(not(windows))]
    {
        let _ = (tx, ctx);
    }
    rx
}

#[cfg(windows)]
fn listen(tx: std::sync::mpsc::Sender<(Vec<String>, Option<String>)>, ctx: egui::Context) {
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
    const PIPE_ACCESS_INBOUND: u32 = 0x1;
    // Gibt es die Pipe schon, gehört sie nicht dieser Instanz
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x8;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const ERROR_PIPE_CONNECTED: u32 = 535;

    let name = crate::winutil::wide(&pipe_name());
    // Byte-Modus, blockierend, nur lokale Clients
    let h = unsafe { CreateNamedPipeW(name.as_ptr(), PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 0, 4096, 0, std::ptr::null()) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return;
    }
    loop {
        let connected = unsafe { ConnectNamedPipe(h, std::ptr::null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED };
        if connected {
            // File nur leihen: der Handle bleibt der Pipe
            let mut f = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(h as _) });
            let mut buf = Vec::new();
            let _ = (&mut *f).take(64 * 1024).read_to_end(&mut buf);
            let msg = parse_message(&String::from_utf8_lossy(&buf));
            if tx.send(msg).is_err() {
                break;
            }
            ctx.request_repaint();
        } else {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        unsafe {
            DisconnectNamedPipe(h);
        }
    }
    unsafe {
        CloseHandle(h);
    }
}

// ---------------------------------------------------------------------------
// Sprungliste über COM (rohe vtables)

#[cfg(windows)]
mod com {
    use core::ffi::c_void;
    use windows_sys::core::GUID;

    type Hr = i32;

    const CLSID_DESTINATION_LIST: GUID = GUID::from_u128(0x77f10cf0_3db5_4966_b520_b7c54fd35ed6);
    const IID_ICUSTOM_DESTINATION_LIST: GUID = GUID::from_u128(0x6332debf_87b5_4670_90c0_5e57b408a49e);
    const CLSID_ENUMERABLE_OBJECT_COLLECTION: GUID = GUID::from_u128(0x2d3468c1_36a7_43b6_ac24_d3f02fd9607a);
    const IID_IOBJECT_COLLECTION: GUID = GUID::from_u128(0x5632b1a4_e38a_400a_928a_d4cd63230295);
    const IID_IOBJECT_ARRAY: GUID = GUID::from_u128(0x92ca9dcd_5622_4bba_a805_5e9f541bd8c9);
    const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
    const IID_ISHELL_LINK_W: GUID = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
    const IID_IPROPERTY_STORE: GUID = GUID::from_u128(0x886d8eeb_8cf2_4446_8d02_cdba1dbdcf99);
    /// PKEY_Title = {F29F85E0-4FF9-1068-AB91-08002B27B3D9}, 2
    const PKEY_TITLE: PropertyKey = PropertyKey { fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9), pid: 2 };

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const CLSCTX_INPROC_SERVER: u32 = 0x1;
    const VT_LPWSTR: u16 = 31;

    #[repr(C)]
    struct PropertyKey {
        fmtid: GUID,
        pid: u32,
    }

    /// PROPVARIANT mit Zeiger-Wert (24 Byte auf x64, 16 auf x86).
    #[repr(C)]
    struct PropVariant {
        vt: u16,
        r1: u16,
        r2: u16,
        r3: u16,
        ptr: *const u16,
        pad: *const c_void,
    }

    #[link(name = "ole32", kind = "raw-dylib")]
    extern "system" {
        fn CoInitializeEx(reserved: *const c_void, coinit: u32) -> Hr;
        fn CoUninitialize();
        fn CoCreateInstance(clsid: *const GUID, outer: *mut c_void, ctx: u32, iid: *const GUID, out: *mut *mut c_void) -> Hr;
    }

    /// Besitzender Schnittstellenzeiger; Release beim Verlassen.
    struct Com(*mut c_void);

    impl Drop for Com {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let f: extern "system" fn(*mut c_void) -> u32 = self.slot(2);
                    f(self.0);
                }
            }
        }
    }

    impl Com {
        /// Funktionszeiger aus der vtable (Index wie in der IDL, IUnknown = 0..2).
        unsafe fn slot<F: Copy>(&self, i: usize) -> F {
            let vtbl = *(self.0 as *const *const *const c_void);
            let p = *vtbl.add(i);
            std::mem::transmute_copy(&p)
        }
        fn create(clsid: &GUID, iid: &GUID) -> Result<Com, Hr> {
            let mut p = std::ptr::null_mut();
            let hr = unsafe { CoCreateInstance(clsid, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, iid, &mut p) };
            if hr < 0 || p.is_null() {
                return Err(hr);
            }
            Ok(Com(p))
        }
        fn query(&self, iid: &GUID) -> Result<Com, Hr> {
            let mut p = std::ptr::null_mut();
            let hr = unsafe {
                let f: extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> Hr = self.slot(0);
                f(self.0, iid, &mut p)
            };
            if hr < 0 || p.is_null() {
                return Err(hr);
            }
            Ok(Com(p))
        }
        fn call_str(&self, i: usize, s: &str) -> Hr {
            let w = crate::winutil::wide(s);
            unsafe {
                let f: extern "system" fn(*mut c_void, *const u16) -> Hr = self.slot(i);
                f(self.0, w.as_ptr())
            }
        }
        fn call_ptr(&self, i: usize, p: *mut c_void) -> Hr {
            unsafe {
                let f: extern "system" fn(*mut c_void, *mut c_void) -> Hr = self.slot(i);
                f(self.0, p)
            }
        }
        fn call0(&self, i: usize) -> Hr {
            unsafe {
                let f: extern "system" fn(*mut c_void) -> Hr = self.slot(i);
                f(self.0)
            }
        }
    }

    fn check(hr: Hr) -> Result<(), Hr> {
        if hr < 0 {
            Err(hr)
        } else {
            Ok(())
        }
    }

    // vtable-Indizes
    // IShellLinkW: SetDescription 7, SetWorkingDirectory 9, GetArguments 10, SetArguments 11, SetIconLocation 17, SetPath 20
    // IPropertyStore: SetValue 6, Commit 7
    // IObjectArray: GetCount 3, GetAt 4; IObjectCollection: AddObject 5
    // ICustomDestinationList: BeginList 4, AppendCategory 5, AddUserTasks 7, CommitList 8, AbortList 11

    fn make_link(exe: &str, workdir: &str, args: &str, title: &str) -> Result<Com, Hr> {
        let link = Com::create(&CLSID_SHELL_LINK, &IID_ISHELL_LINK_W)?;
        check(link.call_str(20, exe))?;
        check(link.call_str(11, args))?;
        check(link.call_str(9, workdir))?;
        check(link.call_str(7, title))?;
        unsafe {
            let w = crate::winutil::wide(exe);
            let f: extern "system" fn(*mut c_void, *const u16, i32) -> Hr = link.slot(17);
            let _ = f(link.0, w.as_ptr(), 0);
        }
        // Anzeigename kommt aus PKEY_Title, ohne ihn lehnt die Taskleiste Aufgaben ab
        let store = link.query(&IID_IPROPERTY_STORE)?;
        let wt = crate::winutil::wide(title);
        let pv = PropVariant { vt: VT_LPWSTR, r1: 0, r2: 0, r3: 0, ptr: wt.as_ptr(), pad: std::ptr::null() };
        unsafe {
            let f: extern "system" fn(*mut c_void, *const PropertyKey, *const PropVariant) -> Hr = store.slot(6);
            check(f(store.0, &PKEY_TITLE, &pv))?;
        }
        check(store.call0(7))?;
        Ok(link)
    }

    /// Argumente der Einträge, die der Benutzer aus der Liste entfernt hat (dürfen nicht wieder rein).
    fn removed_args(removed: &Com) -> Vec<String> {
        let mut out = Vec::new();
        let mut n = 0u32;
        unsafe {
            let f: extern "system" fn(*mut c_void, *mut u32) -> Hr = removed.slot(3);
            if f(removed.0, &mut n) < 0 {
                return out;
            }
        }
        for i in 0..n {
            let mut p = std::ptr::null_mut();
            let hr = unsafe {
                let f: extern "system" fn(*mut c_void, u32, *const GUID, *mut *mut c_void) -> Hr = removed.slot(4);
                f(removed.0, i, &IID_ISHELL_LINK_W, &mut p)
            };
            if hr < 0 || p.is_null() {
                continue;
            }
            let link = Com(p);
            let mut buf = vec![0u16; 1024];
            let hr = unsafe {
                let f: extern "system" fn(*mut c_void, *mut u16, i32) -> Hr = link.slot(10);
                f(link.0, buf.as_mut_ptr(), buf.len() as i32)
            };
            if hr >= 0 {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                out.push(String::from_utf16_lossy(&buf[..len]));
            }
        }
        out
    }

    fn collection(links: Vec<Com>) -> Result<Com, Hr> {
        let coll = Com::create(&CLSID_ENUMERABLE_OBJECT_COLLECTION, &IID_IOBJECT_COLLECTION)?;
        for l in &links {
            check(coll.call_ptr(5, l.0))?;
        }
        coll.query(&IID_IOBJECT_ARRAY)
    }

    /// Baut die Sprungliste: eigene Kategorie mit Verbindungen, darunter die festen Aufgaben.
    pub fn build_jump_list(category: &str, items: &[(String, String)], tasks: &[(String, String)]) -> Result<(), Hr> {
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
        let workdir = crate::winutil::exe_dir().display().to_string();
        let init = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED) };
        let res = (|| -> Result<(), Hr> {
            let list = Com::create(&CLSID_DESTINATION_LIST, &IID_ICUSTOM_DESTINATION_LIST)?;
            let mut slots = 0u32;
            let mut removed = std::ptr::null_mut();
            unsafe {
                let f: extern "system" fn(*mut c_void, *mut u32, *const GUID, *mut *mut c_void) -> Hr = list.slot(4);
                check(f(list.0, &mut slots, &IID_IOBJECT_ARRAY, &mut removed))?;
            }
            let removed = Com(removed);
            let gone = if removed.0.is_null() { Vec::new() } else { removed_args(&removed) };
            let inner = || -> Result<(), Hr> {
                let mut links = Vec::new();
                for (title, args) in items {
                    if gone.iter().any(|g| g == args) {
                        continue;
                    }
                    links.push(make_link(&exe, &workdir, args, title)?);
                }
                if !links.is_empty() {
                    let arr = collection(links)?;
                    let w = crate::winutil::wide(category);
                    unsafe {
                        let f: extern "system" fn(*mut c_void, *const u16, *mut c_void) -> Hr = list.slot(5);
                        // schlägt z. B. fehl, wenn Dateizuordnungen fehlen; Aufgaben trotzdem setzen
                        let _ = f(list.0, w.as_ptr(), arr.0);
                    }
                }
                let mut task_links = Vec::new();
                for (title, args) in tasks {
                    task_links.push(make_link(&exe, &workdir, args, title)?);
                }
                let arr = collection(task_links)?;
                check(list.call_ptr(7, arr.0))?;
                check(list.call0(8))
            };
            let r = inner();
            if r.is_err() {
                let _ = list.call0(11);
            }
            r
        })();
        if init >= 0 {
            unsafe { CoUninitialize() };
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_roundtrip() {
        let (ids, task) = parse_message("DACCDD86-AF38-44E6-A6F5-168C16A5BE60;{11111111-1111-1111-1111-111111111111}|/LockApplication");
        assert_eq!(ids, vec!["DACCDD86-AF38-44E6-A6F5-168C16A5BE60".to_string(), "11111111-1111-1111-1111-111111111111".to_string()]);
        assert_eq!(task.as_deref(), Some("LockApplication"));
        let (ids, task) = parse_message("|");
        assert!(ids.is_empty() && task.is_none());
    }

    /// Baut eine echte Sprungliste für das Testprogramm (REMOTEJECT_TEST_JUMPLIST=1).
    #[cfg(windows)]
    #[test]
    fn jump_list_live() {
        if std::env::var_os("REMOTEJECT_TEST_JUMPLIST").is_none() {
            return;
        }
        let items = vec![("Testverbindung".to_string(), "--open \"C:\\x\\Test.rdpm\"".to_string())];
        let tasks = vec![("Neue Verbindung".to_string(), "/ShowNewConnectionDialog".to_string())];
        assert_eq!(com::build_jump_list("Verbindungen", &items, &tasks), Ok(()));
    }

    /// Zweite "Instanz" im selben Prozess schickt Aufträge an den Listener (REMOTEJECT_TEST_PIPE=1).
    #[cfg(windows)]
    #[test]
    fn pipe_forward_live() {
        if std::env::var_os("REMOTEJECT_TEST_PIPE").is_none() {
            return;
        }
        let rx = start_listener(egui::Context::default());
        assert!(!forward_to_running(&[], None), "erste Instanz besitzt den Mutex");
        let id = "DACCDD86-AF38-44E6-A6F5-168C16A5BE60".to_string();
        assert!(forward_to_running(std::slice::from_ref(&id), Some("LockApplication")));
        let (ids, task) = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(ids, vec![id]);
        assert_eq!(task.as_deref(), Some("LockApplication"));
        assert!(forward_to_running(&[], None));
        let (ids, task) = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(ids.is_empty() && task.is_none());
    }

    #[test]
    fn rdpm_roundtrip() {
        let Ok(dir) = std::env::var("REMOTEJECT_TEST_DIR").map(PathBuf::from) else { return };
        let p = dir.join("rdpm-test").join("a.rdpm");
        let ids = vec!["DACCDD86-AF38-44E6-A6F5-168C16A5BE60".to_string()];
        write_rdpm(&p, &ids).unwrap();
        assert_eq!(read_rdpm(&p.display().to_string()), ids);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}
