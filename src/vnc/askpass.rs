//! Antworten für `ssh.exe` über `SSH_ASKPASS`: ssh startet dafür die eigene exe mit dem Fragetext als
//! einzigem Argument und liest die Antwort von deren Standardausgabe. Die exe erkennt den Hilfsmodus
//! an der Umgebungsvariable [`ENV`] (`helper`, in `main` vor allem anderen) und holt die Antwort über
//! eine Named Pipe vom laufenden Programm ([`serve`]).
//!
//! Die Pipe hat einen zufälligen Namen, ist nur für den eigenen Windows-Benutzer offen, nimmt keine
//! Verbindung aus dem Netz an und gilt für einen Tunnel: sie schließt, sobald er steht. Antworten
//! bekommt nur ein Prozess, den der Aufrufer zulässt (Nachfahre des gestarteten ssh) und der den
//! Token kennt.

use super::bridge::same;
use crate::winutil::wide;
use std::io::{Error, Read, Result, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent, WaitForSingleObject};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use zeroize::Zeroizing;

/// `<Pipe>|<Token>`, nur in der Umgebung des gestarteten ssh.
pub const ENV: &str = "REMOTEJECT_ASKPASS";
const PREFIX: &str = "RdpmAskpass_";
/// Längste Nachricht (der Fragetext kann vom Server kommen)
const MAX_MESSAGE: usize = 64 * 1024;
/// Frist für eine Nachricht, sobald die Gegenseite verbunden ist
const TALK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(serde::Serialize, serde::Deserialize)]
struct Call {
    token: String,
    prompt: String,
    /// `SSH_ASKPASS_PROMPT`: "confirm" bei reinen Bestätigungen, "none" bei Hinweisen
    hint: String,
}

/// Was ssh wissen will.
pub struct Request {
    pub prompt: String,
    pub hint: String,
    /// Prozess, der fragt
    pub pid: u32,
}

// ---- Hilfsmodus ------------------------------------------------------------------------

/// Hilfsmodus: `Some(Rückgabewert)`, wenn ssh die exe als `SSH_ASKPASS` gestartet hat. Ohne gültigen
/// Token kommt nichts auf die Ausgabe. Öffnet weder Datenbank noch Fenster.
pub fn helper() -> Option<i32> {
    let v = std::env::var_os(ENV)?;
    let prompt = std::env::args_os().nth(1).map(|a| a.to_string_lossy().into_owned()).unwrap_or_default();
    let hint = std::env::var("SSH_ASKPASS_PROMPT").unwrap_or_default();
    let answer = ask(&v.to_string_lossy(), prompt, hint);
    let done = answer.is_some_and(|a| {
        let mut out = std::io::stdout();
        out.write_all(a.as_bytes()).and_then(|_| out.write_all(b"\n")).and_then(|_| out.flush()).is_ok()
    });
    Some(if done { 0 } else { 1 })
}

fn ask(env: &str, prompt: String, hint: String) -> Option<Zeroizing<String>> {
    let (pipe, token) = env.split_once('|')?;
    pipe.strip_prefix(PREFIX).filter(|id| id.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let path = format!(r"\\.\pipe\{pipe}");
    let until = Instant::now() + TALK_TIMEOUT;
    let mut f = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
            Ok(f) => break f,
            // Die vorige Frage ist gerade noch nicht abgeräumt
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return None,
        }
    };
    let mut msg = serde_json::to_vec(&Call { token: token.into(), prompt, hint }).ok()?;
    msg.push(b'\n');
    f.write_all(&msg).ok()?;
    // Platz für die längste Antwort, damit beim Wachsen keine Reste im Speicher bleiben
    let (mut got, mut buf) = (Zeroizing::new(Vec::with_capacity(MAX_MESSAGE)), Zeroizing::new([0u8; 1024]));
    while !got.ends_with(b"\n") {
        let n = f.read(&mut buf[..]).ok().filter(|n| *n > 0 && got.len() + n <= MAX_MESSAGE)?;
        got.extend_from_slice(&buf[..n]);
    }
    serde_json::from_slice::<String>(&got).ok().map(Zeroizing::new)
}

// ---- Gegenstelle im Programm -----------------------------------------------------------

/// Macht die Pipe auf und beantwortet Fragen, bis `quit` gilt. `allowed`: darf dieser Prozess fragen?
/// `answer` darf warten (Rückfrage an den Benutzer), sieht dabei aber selbst nach `quit`; `None`
/// lehnt ab. Gibt den Wert für [`ENV`] zurück.
pub fn serve(
    quit: impl Fn() -> bool + Send + 'static,
    allowed: impl Fn(u32) -> bool + Send + 'static,
    mut answer: impl FnMut(Request) -> Option<Zeroizing<String>> + Send + 'static,
) -> std::result::Result<String, String> {
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let name = format!("{PREFIX}{}", hex(&rand::random::<[u8; 16]>()));
    let token = hex(&rand::random::<[u8; 32]>());
    let pipe = Pipe::create(&name).map_err(|e| e.to_string())?;
    let env = format!("{name}|{token}");
    std::thread::Builder::new()
        .name("vnc-askpass".into())
        .spawn(move || {
            while !quit() {
                match pipe.connect(&quit) {
                    Ok(()) => {
                        let _ = pipe.talk(&token, &quit, &allowed, &mut answer);
                    }
                    Err(_) if quit() => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
                // SAFETY: eigene Pipe
                unsafe { DisconnectNamedPipe(pipe.raw()) };
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(env)
}

/// Eigene Seite der Pipe. Überlappt, damit jedes Warten mit `quit` endet.
struct Pipe {
    h: OwnedHandle,
    event: OwnedHandle,
}

impl Pipe {
    fn create(name: &str) -> Result<Pipe> {
        let sd = OwnerOnly::new()?;
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: 0 };
        let path = wide(&format!(r"\\.\pipe\{name}"));
        // SAFETY: nullterminierter Name, `sa` und der Deskriptor leben über den Aufruf; die Handles
        // gehören danach nur dieser Struktur
        unsafe {
            let h = CreateNamedPipeW(
                path.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                &sa,
            );
            if h == INVALID_HANDLE_VALUE {
                return Err(Error::last_os_error());
            }
            let h = OwnedHandle::from_raw_handle(h as _);
            let e = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
            if e.is_null() {
                return Err(Error::last_os_error());
            }
            Ok(Pipe { h, event: OwnedHandle::from_raw_handle(e as _) })
        }
    }

    fn raw(&self) -> HANDLE {
        self.h.as_raw_handle() as HANDLE
    }

    /// Führt `op` aus und wartet auf das Ende, auf `quit` oder bis `until`.
    fn run(&self, quit: &dyn Fn() -> bool, until: Option<Instant>, op: impl FnOnce(HANDLE, *mut OVERLAPPED) -> BOOL) -> Result<usize> {
        // SAFETY: `ov` und der Puffer von `op` leben, bis der Vorgang beendet oder abgebrochen und
        // abgewartet ist
        unsafe {
            let event = self.event.as_raw_handle() as HANDLE;
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = event;
            ResetEvent(event);
            if op(self.raw(), &mut ov) == 0 {
                match GetLastError() {
                    ERROR_IO_PENDING => {}
                    ERROR_PIPE_CONNECTED => return Ok(0),
                    e => return Err(Error::from_raw_os_error(e as i32)),
                }
            }
            let mut n = 0;
            while WaitForSingleObject(event, 50) != WAIT_OBJECT_0 {
                if quit() || until.is_some_and(|u| Instant::now() >= u) {
                    CancelIoEx(self.raw(), &ov);
                    GetOverlappedResult(self.raw(), &ov, &mut n, 1);
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
            }
            if GetOverlappedResult(self.raw(), &ov, &mut n, 0) == 0 {
                return Err(Error::last_os_error());
            }
            Ok(n as usize)
        }
    }

    fn connect(&self, quit: &dyn Fn() -> bool) -> Result<()> {
        // SAFETY: `run` hält Pipe und `ov` am Leben
        self.run(quit, None, |h, ov| unsafe { ConnectNamedPipe(h, ov) }).map(|_| ())
    }

    fn read(&self, quit: &dyn Fn() -> bool, buf: &mut [u8]) -> Result<usize> {
        let (p, n) = (buf.as_mut_ptr(), buf.len() as u32);
        // SAFETY: wie `connect`, der Puffer lebt bis zum Ende von `run`
        self.run(quit, Some(Instant::now() + TALK_TIMEOUT), |h, ov| unsafe { ReadFile(h, p, n, std::ptr::null_mut(), ov) })
    }

    fn write(&self, quit: &dyn Fn() -> bool, mut rest: &[u8]) -> Result<()> {
        while !rest.is_empty() {
            let (p, n) = (rest.as_ptr(), rest.len() as u32);
            // SAFETY: wie `read`
            let n = self.run(quit, Some(Instant::now() + TALK_TIMEOUT), |h, ov| unsafe { WriteFile(h, p, n, std::ptr::null_mut(), ov) })?;
            rest = rest.get(n..).filter(|_| n > 0).ok_or(std::io::ErrorKind::WriteZero)?;
        }
        Ok(())
    }

    /// Eine Frage und ihre Antwort; abgelehnt wird, indem die Verbindung ohne Antwort endet.
    fn talk(&self, token: &str, quit: &dyn Fn() -> bool, allowed: &dyn Fn(u32) -> bool, answer: &mut dyn FnMut(Request) -> Option<Zeroizing<String>>) -> Result<()> {
        let refuse = || Error::from(std::io::ErrorKind::PermissionDenied);
        let mut pid = 0;
        // SAFETY: eigene Pipe, gültiger Zeiger
        if unsafe { GetNamedPipeClientProcessId(self.raw(), &mut pid) } == 0 || !allowed(pid) {
            return Err(refuse());
        }
        let (mut msg, mut buf) = (Vec::new(), [0u8; 4096]);
        while !msg.ends_with(b"\n") {
            let n = self.read(quit, &mut buf)?;
            if n == 0 || msg.len() + n > MAX_MESSAGE {
                return Err(refuse());
            }
            msg.extend_from_slice(&buf[..n]);
        }
        let call: Call = serde_json::from_slice(&msg).map_err(|_| refuse())?;
        if !same(&call.token, token) {
            return Err(refuse());
        }
        let answer = answer(Request { prompt: call.prompt, hint: call.hint, pid }).ok_or_else(refuse)?;
        let mut out = Zeroizing::new(serde_json::to_vec(answer.as_str())?);
        out.push(b'\n');
        self.write(quit, &out)?;
        // Trennen verwirft Ungelesenes: warten, bis die Gegenseite gelesen und geschlossen hat
        let _ = self.read(quit, &mut buf);
        Ok(())
    }
}

/// Zugriff nur für den angemeldeten Windows-Benutzer.
pub(crate) struct OwnerOnly(pub(crate) PSECURITY_DESCRIPTOR);

impl OwnerOnly {
    fn new() -> Result<OwnerOnly> {
        OwnerOnly::from_sddl(&format!("D:P(A;;GA;;;{})", own_sid()?))
    }

    /// Deskriptor aus SDDL, etwa `D:P(A;;FA;;;<own_sid>)` für eine Datei.
    pub(crate) fn from_sddl(sddl: &str) -> Result<OwnerOnly> {
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let sddl = wide(sddl);
        // SAFETY: nullterminierter Text; den Deskriptor gibt `Drop` mit LocalFree zurück
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) } == 0 {
            return Err(Error::last_os_error());
        }
        Ok(OwnerOnly(sd))
    }
}

/// SID des angemeldeten Windows-Benutzers als Text (`S-1-5-21-…`).
pub(crate) fn own_sid() -> Result<String> {
    // SAFETY: Puffer mit der Ausrichtung von u64, Größe übergeben; die SID zeigt hinein und wird
    // nur gelesen, solange er lebt. Von Windows angelegter Text geht mit LocalFree zurück
    unsafe {
        let mut t: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t) == 0 {
            return Err(Error::last_os_error());
        }
        let t = OwnedHandle::from_raw_handle(t as _);
        let (mut buf, mut n) = ([0u64; 64], 0);
        if GetTokenInformation(t.as_raw_handle() as HANDLE, TokenUser, buf.as_mut_ptr() as _, std::mem::size_of_val(&buf) as u32, &mut n) == 0 {
            return Err(Error::last_os_error());
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid, &mut text) == 0 {
            return Err(Error::last_os_error());
        }
        let len = (0..).take_while(|i| *text.add(*i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text as _);
        Ok(sid)
    }
}

impl Drop for OwnerOnly {
    fn drop(&mut self) {
        // SAFETY: von Windows mit LocalAlloc angelegt
        unsafe { LocalFree(self.0 as _) };
    }
}

/// Im Test ist die eigene exe das Testprogramm: startet ssh es als `SSH_ASKPASS`, läuft noch vor
/// dessen `main` derselbe Hilfsmodus wie in `crate::main`.
#[cfg(test)]
#[used]
#[link_section = ".CRT$XCU"]
static TEST_HELPER: extern "C" fn() = {
    extern "C" fn run() {
        if let Some(code) = helper() {
            std::process::exit(code);
        }
    }
    run
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    /// (Rückgabewert, Ausgabe) der eigenen exe im Hilfsmodus
    fn call(env: &str, prompt: &str, hint: Option<&str>) -> (Option<i32>, String) {
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        c.arg(prompt).env(ENV, env).env_remove("SSH_ASKPASS_PROMPT").creation_flags(0x0800_0000);
        if let Some(h) = hint {
            c.env("SSH_ASKPASS_PROMPT", h);
        }
        let o = c.output().unwrap();
        (o.status.code(), String::from_utf8(o.stdout).unwrap())
    }

    struct End(Arc<AtomicBool>);
    impl Drop for End {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    type Seen = Arc<Mutex<Vec<(String, String)>>>;

    fn server(allow: bool) -> (String, Seen, End) {
        let (quit, seen) = (Arc::new(AtomicBool::new(false)), Seen::default());
        let (q, s) = (quit.clone(), seen.clone());
        let env = serve(
            move || q.load(Ordering::SeqCst),
            move |pid| allow && pid != std::process::id(),
            move |r| {
                s.lock().unwrap().push((r.prompt.clone(), r.hint));
                (r.prompt != "nein").then(|| Zeroizing::new("Schlüssel \"€\" ".to_string()))
            },
        )
        .unwrap();
        (env, seen, End(quit))
    }

    #[test]
    fn helper_gets_answers_over_the_pipe() {
        let (env, seen, _end) = server(true);
        let prompt = "(a@b) Grüße \"x\" \\\" --update-sign y\\\\\" z\nZeile 2: ";
        assert_eq!(call(&env, prompt, None), (Some(0), "Schlüssel \"€\" \n".into()));
        assert_eq!(call(&env, "Zweite Frage", Some("confirm")), (Some(0), "Schlüssel \"€\" \n".into()));
        assert_eq!(call(&env, "nein", None), (Some(1), String::new()), "abgelehnt");
        assert_eq!(*seen.lock().unwrap(), [(prompt.to_string(), String::new()), ("Zweite Frage".into(), "confirm".into()), ("nein".into(), String::new())]);
    }

    /// Ohne richtigen Token, aus einem fremden Prozess oder ohne Gegenstelle: nichts auf der Ausgabe,
    /// und die Frage kommt gar nicht erst an.
    #[test]
    fn helper_says_nothing_without_permission() {
        let (env, seen, end) = server(true);
        let (pipe, token) = env.split_once('|').unwrap();
        assert!(token.len() == 64 && pipe.len() == PREFIX.len() + 32);
        let wrong = format!("{pipe}|{}", "0".repeat(64));
        let short = format!("{pipe}|");
        for e in [wrong.as_str(), &short, pipe, "", "|", "RdpmAskpass_00|00", r"RdpmAskpass_..\x|00"] {
            assert_eq!(call(e, "Frage", None), (Some(1), String::new()), "{e}");
        }
        let (foreign, seen2, _end2) = server(false);
        assert_eq!(call(&foreign, "Frage", None), (Some(1), String::new()), "fremder Prozess");
        assert!(seen.lock().unwrap().is_empty() && seen2.lock().unwrap().is_empty());
        assert_eq!(call(&env, "Frage", None).0, Some(0), "danach geht es weiter");
        drop(end);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(call(&env, "Frage", None), (Some(1), String::new()), "Tunnel steht: Kanal zu");
    }

    #[test]
    fn pipe_is_only_for_this_user() {
        use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SE_KERNEL_OBJECT};
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
        let name = format!("{PREFIX}{:032x}", rand::random::<u128>());
        let p = Pipe::create(&name).unwrap();
        assert!(Pipe::create(&name).is_err(), "Name schon vergeben");
        // SAFETY: gültiges Handle, Rückgaben werden freigegeben
        let sddl = unsafe {
            let (mut sd, mut text, mut n) = (std::ptr::null_mut(), std::ptr::null_mut(), 0);
            let (no, none) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(GetSecurityInfo(p.raw(), SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION, no, no, none, none, &mut sd), 0);
            assert_ne!(ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, &mut n), 0);
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, n as usize));
            LocalFree(text as _);
            LocalFree(sd as _);
            s
        };
        let sid = sddl.rsplit_once(";;;").unwrap().1;
        assert!(sddl.starts_with("D:P(A;") && sddl.matches('(').count() == 1 && (sid.starts_with("S-1-") || sid.starts_with("LA)")), "{sddl}");
    }
}
