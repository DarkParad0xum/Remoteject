//! Pseudokonsole (ConPTY) für das Terminal. Eigener Start statt `alacritty_terminal::tty`, damit
//! das Programm angehalten startet, in den Job kommt und erst dann losläuft (wie der VNC-Tunnel):
//! so entkommt auch kein Kindprozess.
//!
//! Die Ausgabe der Pseudokonsole endet nicht von selbst, wenn das Programm endet. Ein Thread wartet
//! deshalb auf das Programm und schließt dann die Pseudokonsole: sie gibt den Rest aus, danach liest
//! der Leser das Ende.

use crate::vnc::ssh::Job;
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Die Pseudokonsole selbst. Schließen beendet ihre Programme, falls sie noch laufen.
struct Console(HPCON);

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: eigene Pseudokonsole, wird genau einmal geschlossen
        unsafe { ClosePseudoConsole(self.0) };
    }
}

/// Was der Wächter-Thread mit der [`Pty`] teilt
struct Shared {
    /// `None`, sobald geschlossen. Die Sperre hält auch beim Schließen, damit `resize` nie eine
    /// geschlossene Pseudokonsole erwischt.
    console: Mutex<Option<Console>>,
    process: OwnedHandle,
}

impl Shared {
    fn close(&self) {
        let mut c = lock(&self.console);
        drop(c.take());
    }
}

/// Ein Programm in einer Pseudokonsole
pub struct Pty {
    shared: Arc<Shared>,
    pid: u32,
    input: Mutex<File>,
    output: Option<File>,
}

fn pipe() -> std::io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut r, mut w): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: zwei neue Handles, gehören danach dem Aufrufer
    unsafe {
        if CreatePipe(&mut r, &mut w, std::ptr::null(), 0) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((OwnedHandle::from_raw_handle(r as _), OwnedHandle::from_raw_handle(w as _)))
    }
}

fn raw(h: &OwnedHandle) -> HANDLE {
    h.as_raw_handle() as HANDLE
}

/// Größe für die Pseudokonsole: (Spalten, Zeilen), nie 0
fn coord((cols, rows): (u16, u16)) -> COORD {
    COORD { X: cols.clamp(2, i16::MAX as u16) as i16, Y: rows.clamp(1, i16::MAX as u16) as i16 }
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().collect()
}

/// Ein Argument nach den Regeln von `CommandLineToArgvW` (wie die C-Laufzeit): in Anführungszeichen
/// nur, wenn nötig, Backslashes vor einem Anführungszeichen verdoppelt.
fn push_arg(out: &mut Vec<u16>, arg: &[u16]) {
    let (quote, slash, space, tab) = (b'"' as u16, b'\\' as u16, b' ' as u16, b'\t' as u16);
    let quoted = arg.is_empty() || arg.iter().any(|c| [quote, space, tab].contains(c));
    if !quoted {
        out.extend_from_slice(arg);
        return;
    }
    out.push(quote);
    let mut slashes = 0;
    for &c in arg {
        if c == slash {
            slashes += 1;
        } else {
            if c == quote {
                out.extend(std::iter::repeat_n(slash, slashes + 1));
            }
            slashes = 0;
        }
        out.push(c);
    }
    out.extend(std::iter::repeat_n(slash, slashes));
    out.push(quote);
}

/// Befehlszeile mit abschließender Null. Der Programmname steht immer in Anführungszeichen, ohne
/// Escapes (die kennt Windows dort nicht, ein Pfad enthält auch kein `"`).
fn command_line(exe: &Path, args: &[String]) -> Vec<u16> {
    let quote = b'"' as u16;
    let mut out = vec![quote];
    out.extend(wide(exe.as_os_str()));
    out.push(quote);
    for a in args {
        out.push(b' ' as u16);
        push_arg(&mut out, &a.encode_utf16().collect::<Vec<_>>());
    }
    out.push(0);
    out
}

/// Umgebung des eigenen Prozesses, darüber `env`. Ein leerer Wert entfernt die Variable.
fn env_block(env: &[(String, String)]) -> Vec<u16> {
    let mine = |k: &std::ffi::OsStr| env.iter().any(|(e, _)| k.to_string_lossy().eq_ignore_ascii_case(e));
    let mut vars: Vec<(Vec<u16>, Vec<u16>)> = std::env::vars_os().filter(|(k, _)| !mine(k)).map(|(k, v)| (wide(&k), wide(&v))).collect();
    vars.extend(env.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (k.encode_utf16().collect(), v.encode_utf16().collect())));
    // Windows erwartet die Namen sortiert, ohne Rücksicht auf Groß- und Kleinschreibung
    vars.sort_by_cached_key(|(k, _)| String::from_utf16_lossy(k).to_uppercase());
    let mut out = Vec::new();
    for (k, v) in vars {
        out.extend(k);
        out.push(b'=' as u16);
        out.extend(v);
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

/// Liste mit dem einen Attribut, der Pseudokonsole
struct Attributes(Vec<usize>);

impl Attributes {
    fn new(console: HPCON) -> std::io::Result<Attributes> {
        let mut len = 0usize;
        // SAFETY: erst nur die Größe erfragen, dann in einen Puffer dieser Größe (ausgerichtet wie
        // ein Zeiger) schreiben; das Attribut ist der Wert des Handles selbst
        unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut len);
            let mut a = Attributes(vec![0usize; len.div_ceil(size_of::<usize>())]);
            if InitializeProcThreadAttributeList(a.list(), 1, 0, &mut len) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if UpdateProcThreadAttribute(a.list(), 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize, console as *const c_void, size_of::<HPCON>(), std::ptr::null_mut(), std::ptr::null()) == 0 {
                let e = std::io::Error::last_os_error();
                DeleteProcThreadAttributeList(a.list());
                a.0.clear();
                return Err(e);
            }
            Ok(a)
        }
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr() as _
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            // SAFETY: mit InitializeProcThreadAttributeList angelegt
            unsafe { DeleteProcThreadAttributeList(self.list()) };
        }
    }
}

/// Startet `exe` in einer neuen Pseudokonsole der Größe `size` (Spalten, Zeilen): angehalten, dann
/// im `job`, dann losgelassen. `env` kommt über die eigene Umgebung, ein leerer Wert entfernt die
/// Variable. Kein eigenes Konsolenfenster.
pub fn spawn(exe: &Path, args: &[String], env: &[(String, String)], cwd: &Path, size: (u16, u16), job: &Job) -> std::io::Result<Pty> {
    let (in_read, in_write) = pipe()?;
    let (out_read, out_write) = pipe()?;
    let mut hpc: HPCON = 0;
    // SAFETY: beide Handles leben, `hpc` wird nur bei Erfolg benutzt
    let hr = unsafe { CreatePseudoConsole(coord(size), raw(&in_read), raw(&out_write), 0, &mut hpc) };
    if hr < 0 {
        return Err(std::io::Error::from_raw_os_error(hr));
    }
    let console = Console(hpc);
    // Die Pseudokonsole hat eigene Kopien: ohne diese hier endet das Lesen mit ihr
    drop((in_read, out_write));
    let mut attrs = Attributes::new(console.0)?;
    let mut cmd = command_line(exe, args);
    let env = env_block(env);
    let mut dir = wide(cwd.as_os_str());
    dir.push(0);
    // SAFETY: alle Zeiger zeigen auf lebende, nullterminierte Puffer bzw. auf `si`/`pi`; die
    // Handles aus `pi` werden unten übernommen
    let pi = unsafe {
        let mut si: STARTUPINFOEXW = std::mem::zeroed();
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // Mit leeren Handles erbt das Programm nicht unsere Standardkanäle, sondern nimmt die
        // Pseudokonsole
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.lpAttributeList = attrs.list();
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;
        if CreateProcessW(std::ptr::null(), cmd.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, flags, env.as_ptr() as _, dir.as_ptr(), &si.StartupInfo, &mut pi) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        pi
    };
    drop(attrs);
    // SAFETY: frische Handles aus CreateProcessW, gehören ab hier nur uns
    let (process, thread) = unsafe { (OwnedHandle::from_raw_handle(pi.hProcess as _), OwnedHandle::from_raw_handle(pi.hThread as _)) };
    let shared = Arc::new(Shared { console: Mutex::new(Some(console)), process });
    let kill = |e: std::io::Error| {
        // SAFETY: eigenes Prozess-Handle
        unsafe { TerminateProcess(raw(&shared.process), 1) };
        e
    };
    job.add_pid(pi.dwProcessId).map_err(kill)?;
    // SAFETY: eigenes Thread-Handle
    if unsafe { ResumeThread(raw(&thread)) } == u32::MAX {
        return Err(kill(std::io::Error::last_os_error()));
    }
    {
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("term-pty-wait".into())
            .spawn(move || {
                // SAFETY: das Handle lebt, solange `shared` lebt
                unsafe { WaitForSingleObject(raw(&shared.process), INFINITE) };
                shared.close();
            })
            .map_err(kill)?;
    }
    Ok(Pty { shared, pid: pi.dwProcessId, input: Mutex::new(File::from(in_write)), output: Some(File::from(out_read)) })
}

impl Pty {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Die Ausgabe des Programms, nur einmal zu haben. Das Lesen endet, wenn das Programm geendet
    /// hat und alles gelesen ist.
    pub fn take_reader(&mut self) -> Option<Box<dyn Read + Send>> {
        self.output.take().map(|f| Box::new(f) as Box<dyn Read + Send>)
    }

    pub fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        lock(&self.input).write_all(bytes)
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Some(c) = &*lock(&self.shared.console) {
            // SAFETY: die Pseudokonsole ist offen, solange die Sperre hält
            unsafe { ResizePseudoConsole(c.0, coord((cols, rows))) };
        }
    }

    /// `None`, solange das Programm läuft
    pub fn exit_code(&self) -> Option<u32> {
        let h = raw(&self.shared.process);
        let mut code = 0;
        // SAFETY: eigenes Prozess-Handle
        unsafe { (WaitForSingleObject(h, 0) == WAIT_OBJECT_0 && GetExitCodeProcess(h, &mut code) != 0).then_some(code) }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.shared.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_quotes_like_msvc() {
        let args: Vec<String> = ["a b", "", "x\"y", "c:\\dir\\", "mit leer\\", "plain"].iter().map(|s| s.to_string()).collect();
        let line = String::from_utf16(&command_line(Path::new("C:\\Program Files\\x.exe"), &args)).unwrap();
        assert_eq!(line, "\"C:\\Program Files\\x.exe\" \"a b\" \"\" \"x\\\"y\" c:\\dir\\ \"mit leer\\\\\" plain\0");
    }

    #[test]
    fn env_block_overrides_and_removes() {
        let block = env_block(&[("REMOTEJECT_PTY_PROBE".into(), "eins".into()), ("PATH".into(), String::new())]);
        let text = String::from_utf16(&block).unwrap();
        let vars: Vec<&str> = text.split('\0').filter(|v| !v.is_empty()).collect();
        assert!(vars.contains(&"REMOTEJECT_PTY_PROBE=eins"));
        assert!(!vars.iter().any(|v| v.to_uppercase().starts_with("PATH=")));
        assert!(text.ends_with("\0\0"));
    }
}
