//! Sitzungen auf Terminalservern (WTS-API): auflisten, abmelden, trennen, Nachricht senden,
//! Prozesse anzeigen und beenden, Spiegeln (Shadow) und Remoteunterstützung vorbereiten. Optional mit anderen Anmeldedaten (LogonUser NEW_CREDENTIALS).

use crate::i18n::t;
use chrono::{DateTime, Local};

#[derive(Clone, Debug, Default)]
pub struct WtsSession {
    pub id: u32,
    pub user: String,
    pub domain: String,
    pub client_name: String,
    pub client_ip: String,
    /// WTS_CONNECTSTATE_CLASS (0 Aktiv, 4 Getrennt, ...)
    pub state: i32,
    pub connect_time: Option<DateTime<Local>>,
    pub disconnect_time: Option<DateTime<Local>>,
    pub logon_time: Option<DateTime<Local>>,
    pub last_input_time: Option<DateTime<Local>>,
    /// Leerlauf in Sekunden
    pub idle: Option<i64>,
}

pub const ST_ACTIVE: i32 = 0;
pub const ST_DISCONNECTED: i32 = 4;
const ST_LISTEN: i32 = 6;

impl WtsSession {
    /// Dieselbe Anmeldung? Der Server vergibt Sitzungsnummern neu, sobald eine frei wird.
    pub fn same_logon(&self, other: &WtsSession) -> bool {
        self.id == other.id && self.user.eq_ignore_ascii_case(&other.user) && self.domain.eq_ignore_ascii_case(&other.domain) && self.logon_time == other.logon_time
    }

    pub fn state_text(&self) -> &'static str {
        match self.state {
            0 => t("Aktiv", "Active"),
            1 => t("Verbunden", "Connected"),
            2 => t("Verbindungsabfrage", "Connect query"),
            3 => t("Spiegeln", "Shadow"),
            4 => t("Getrennt", "Disconnected"),
            5 => t("Leerlauf", "Idle"),
            6 => t("Abhören", "Listen"),
            7 => t("Zurückgesetzt", "Reset"),
            8 => t("Heruntergefahren", "Down"),
            9 => t("Initialisierung", "Init"),
            _ => "?",
        }
    }
}

/// Anmeldedaten für Zugriffe auf einen fremden Server (Benutzer, Domäne, Kennwort).
#[derive(Clone, Debug, Default)]
pub struct WtsCred {
    pub user: String,
    pub domain: String,
    pub password: String,
}

/// FILETIME (100 ns seit 1601, UTC) in lokale Zeit.
pub fn filetime_local(v: i64) -> Option<DateTime<Local>> {
    if v <= 0 {
        return None;
    }
    let secs = v / 10_000_000 - 11_644_473_600;
    let nanos = ((v % 10_000_000) * 100) as u32;
    DateTime::from_timestamp(secs, nanos).map(|d| d.with_timezone(&Local))
}

fn is_local(server: &str) -> bool {
    let s = server.trim();
    if s.is_empty() || s == "." || s.eq_ignore_ascii_case("localhost") || s == "127.0.0.1" || s == "::1" {
        return true;
    }
    std::env::var("COMPUTERNAME").map(|c| c.eq_ignore_ascii_case(s)).unwrap_or(false)
}

/// Benutzername ohne "DOMÄNE\" und ohne "@upn".
fn bare_user(u: &str) -> String {
    let u = u.rsplit('\\').next().unwrap_or(u);
    u.split('@').next().unwrap_or(u).trim().to_lowercase()
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::winutil::wide;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{ImpersonateLoggedOnUser, LogonUserW, RevertToSelf, LOGON32_LOGON_NEW_CREDENTIALS, LOGON32_PROVIDER_WINNT50};
    use windows_sys::Win32::System::RemoteDesktop::*;

    fn last_error() -> String {
        std::io::Error::last_os_error().to_string()
    }

    /// Offene Verbindung zum Server; schließt sich selbst.
    pub struct Server {
        h: HANDLE,
        own: bool,
    }

    impl Server {
        pub fn open(name: &str) -> Result<Server, String> {
            if is_local(name) {
                return Ok(Server { h: WTS_CURRENT_SERVER_HANDLE, own: false });
            }
            let w = wide(name.trim());
            let h = unsafe { WTSOpenServerW(w.as_ptr()) };
            if h.is_null() {
                return Err(last_error());
            }
            Ok(Server { h, own: true })
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            if self.own {
                unsafe { WTSCloseServer(self.h) };
            }
        }
    }

    unsafe fn query(h: HANDLE, id: u32, class: WTS_INFO_CLASS) -> Option<Vec<u8>> {
        let mut buf: windows_sys::core::PWSTR = std::ptr::null_mut();
        let mut n: u32 = 0;
        if WTSQuerySessionInformationW(h, id, class, &mut buf, &mut n) == 0 || buf.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(buf as *const u8, n as usize).to_vec();
        WTSFreeMemory(buf as *mut _);
        Some(v)
    }

    fn utf16_bytes(b: &[u8]) -> String {
        let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
        String::from_utf16_lossy(&u)
    }

    fn utf16_arr(a: &[u16]) -> String {
        let n = a.iter().position(|c| *c == 0).unwrap_or(a.len());
        String::from_utf16_lossy(&a[..n])
    }

    unsafe fn pwstr(p: windows_sys::core::PWSTR) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }

    fn client_ip(b: &[u8]) -> String {
        if b.len() < std::mem::size_of::<WTS_CLIENT_ADDRESS>() {
            return String::new();
        }
        let a: WTS_CLIENT_ADDRESS = unsafe { std::ptr::read_unaligned(b.as_ptr() as *const WTS_CLIENT_ADDRESS) };
        match a.AddressFamily {
            2 => {
                let x = &a.Address[2..6];
                if x.iter().all(|v| *v == 0) {
                    String::new()
                } else {
                    format!("{}.{}.{}.{}", x[0], x[1], x[2], x[3])
                }
            }
            23 => {
                let mut o = [0u8; 16];
                o.copy_from_slice(&a.Address[2..18]);
                std::net::Ipv6Addr::from(o).to_string()
            }
            _ => String::new(),
        }
    }

    pub fn list(server: &str) -> Result<Vec<WtsSession>, String> {
        let srv = Server::open(server)?;
        let mut out = Vec::new();
        unsafe {
            let mut p: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
            let mut count: u32 = 0;
            if WTSEnumerateSessionsW(srv.h, 0, 1, &mut p, &mut count) == 0 {
                return Err(last_error());
            }
            let items = std::slice::from_raw_parts(p, count as usize).to_vec();
            WTSFreeMemory(p as *mut _);
            for it in items {
                if it.State == ST_LISTEN {
                    continue;
                }
                let mut s = WtsSession { id: it.SessionId, state: it.State, ..Default::default() };
                if let Some(b) = query(srv.h, it.SessionId, WTSSessionInfo) {
                    if b.len() >= std::mem::size_of::<WTSINFOW>() {
                        let i: WTSINFOW = std::ptr::read_unaligned(b.as_ptr() as *const WTSINFOW);
                        s.user = utf16_arr(&i.UserName);
                        s.domain = utf16_arr(&i.Domain);
                        s.connect_time = filetime_local(i.ConnectTime);
                        s.disconnect_time = filetime_local(i.DisconnectTime);
                        s.logon_time = filetime_local(i.LogonTime);
                        s.last_input_time = filetime_local(i.LastInputTime);
                        let now = i.CurrentTime;
                        s.idle = if s.state == ST_DISCONNECTED && i.DisconnectTime > 0 && now > i.DisconnectTime {
                            Some((now - i.DisconnectTime) / 10_000_000)
                        } else if i.LastInputTime > 0 && now > i.LastInputTime {
                            Some((now - i.LastInputTime) / 10_000_000)
                        } else {
                            None
                        };
                    }
                }
                // Benutzer und Domäne in voller Länge (WTSINFOW kürzt auf 20 bzw. 16 Zeichen)
                if let Some(b) = query(srv.h, it.SessionId, WTSUserName) {
                    let u = utf16_bytes(&b);
                    if !u.is_empty() {
                        s.user = u;
                    }
                }
                if let Some(b) = query(srv.h, it.SessionId, WTSDomainName) {
                    let d = utf16_bytes(&b);
                    if !d.is_empty() {
                        s.domain = d;
                    }
                }
                if let Some(b) = query(srv.h, it.SessionId, WTSClientName) {
                    s.client_name = utf16_bytes(&b);
                }
                if let Some(b) = query(srv.h, it.SessionId, WTSClientAddress) {
                    s.client_ip = client_ip(&b);
                }
                out.push(s);
            }
        }
        Ok(out)
    }

    pub fn logoff(server: &str, id: u32) -> Result<(), String> {
        let srv = Server::open(server)?;
        if unsafe { WTSLogoffSession(srv.h, id, 0) } == 0 {
            return Err(last_error());
        }
        Ok(())
    }

    pub fn disconnect(server: &str, id: u32) -> Result<(), String> {
        let srv = Server::open(server)?;
        if unsafe { WTSDisconnectSession(srv.h, id, 0) } == 0 {
            return Err(last_error());
        }
        Ok(())
    }

    pub fn send_message(server: &str, id: u32, title: &str, text: &str) -> Result<(), String> {
        let srv = Server::open(server)?;
        let tw: Vec<u16> = title.encode_utf16().collect();
        let mw: Vec<u16> = text.encode_utf16().collect();
        let mut resp = 0;
        // MB_OK | MB_ICONINFORMATION, nicht auf Antwort warten
        let ok = unsafe { WTSSendMessageW(srv.h, id, tw.as_ptr(), (tw.len() * 2) as u32, mw.as_ptr(), (mw.len() * 2) as u32, 0x40, 0, &mut resp, 0) };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(())
    }

    pub fn processes(server: &str, session: Option<u32>) -> Result<Vec<(u32, String, u32)>, String> {
        let srv = Server::open(server)?;
        let mut out = Vec::new();
        unsafe {
            let mut p: *mut WTS_PROCESS_INFOW = std::ptr::null_mut();
            let mut count: u32 = 0;
            if WTSEnumerateProcessesW(srv.h, 0, 1, &mut p, &mut count) == 0 {
                return Err(last_error());
            }
            for it in std::slice::from_raw_parts(p, count as usize) {
                if session.map(|s| s == it.SessionId).unwrap_or(true) {
                    out.push((it.ProcessId, pwstr(it.pProcessName), it.SessionId));
                }
            }
            WTSFreeMemory(p as *mut _);
        }
        out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()).then(a.0.cmp(&b.0)));
        Ok(out)
    }

    pub fn kill_process(server: &str, pid: u32) -> Result<(), String> {
        let srv = Server::open(server)?;
        if unsafe { WTSTerminateProcess(srv.h, pid, 1) } == 0 {
            return Err(last_error());
        }
        Ok(())
    }

    /// Benutzer und Domäne getrennt; `FIRMA\anna` im Benutzerfeld gewinnt.
    fn user_domain(c: &WtsCred) -> (String, String) {
        match c.user.split_once('\\') {
            Some((d, u)) => (u.to_string(), d.to_string()),
            None => (c.user.clone(), c.domain.clone()),
        }
    }

    /// Startet ein PowerShell-Skript unsichtbar, das im Netz als `c` auftritt und hier der eigene Benutzer bleibt (wie
    /// `runas /netonly`). Das Kennwort geht nur an Windows, nicht in die Befehlszeile. Gewartet wird nicht.
    pub fn run_as(c: &WtsCred, script: &str) -> Result<(), String> {
        use base64::Engine;
        use windows_sys::Win32::System::Threading::{CreateProcessWithLogonW, CREATE_NO_WINDOW, LOGON_NETCREDENTIALS_ONLY, PROCESS_INFORMATION, STARTUPINFOW};
        let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let exe = crate::winutil::system_file("WindowsPowerShell\\v1.0\\powershell.exe").display().to_string();
        let line = format!("\"{exe}\" -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}", base64::engine::general_purpose::STANDARD.encode(utf16));
        let (user, domain) = user_domain(c);
        let (wu, wd, mut wp, we, mut wl) = (wide(&user), wide(&domain), wide(&c.password), wide(&exe), wide(&line));
        // Nicht der eigene Ordner: ein Netzlaufwerk gibt es in der neuen Anmeldung nicht
        let dir = wide(&std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()));
        let dom_ptr = if domain.is_empty() { std::ptr::null() } else { wd.as_ptr() };
        let r = unsafe {
            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            let ok = CreateProcessWithLogonW(wu.as_ptr(), dom_ptr, wp.as_ptr(), LOGON_NETCREDENTIALS_ONLY, we.as_ptr(), wl.as_mut_ptr(), CREATE_NO_WINDOW, std::ptr::null(), dir.as_ptr(), &si, &mut pi);
            if ok == 0 {
                Err(last_error())
            } else {
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                Ok(())
            }
        };
        wp.fill(0);
        r
    }

    /// Führt `f` im aktuellen Thread mit fremden Netzwerk-Anmeldedaten aus.
    pub fn as_user<R>(cred: Option<&WtsCred>, f: impl FnOnce() -> R) -> R {
        let Some(c) = cred.filter(|c| !c.user.trim().is_empty() && !c.password.is_empty()) else { return f() };
        let (user, domain) = user_domain(c);
        let (wu, wd, wp) = (wide(&user), wide(&domain), wide(&c.password));
        let mut token: HANDLE = std::ptr::null_mut();
        let dom_ptr = if domain.is_empty() { std::ptr::null() } else { wd.as_ptr() };
        let ok = unsafe { LogonUserW(wu.as_ptr(), dom_ptr, wp.as_ptr(), LOGON32_LOGON_NEW_CREDENTIALS, LOGON32_PROVIDER_WINNT50, &mut token) };
        if ok == 0 || token.is_null() {
            return f();
        }
        let imp = unsafe { ImpersonateLoggedOnUser(token) } != 0;
        let r = f();
        unsafe {
            if imp {
                RevertToSelf();
            }
            CloseHandle(token);
        }
        r
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    const NA: &str = "WTS ist nur unter Windows verfügbar";
    pub fn list(_s: &str) -> Result<Vec<WtsSession>, String> {
        Err(NA.into())
    }
    pub fn logoff(_s: &str, _i: u32) -> Result<(), String> {
        Err(NA.into())
    }
    pub fn disconnect(_s: &str, _i: u32) -> Result<(), String> {
        Err(NA.into())
    }
    pub fn send_message(_s: &str, _i: u32, _t: &str, _x: &str) -> Result<(), String> {
        Err(NA.into())
    }
    pub fn processes(_s: &str, _i: Option<u32>) -> Result<Vec<(u32, String, u32)>, String> {
        Err(NA.into())
    }
    pub fn kill_process(_s: &str, _p: u32) -> Result<(), String> {
        Err(NA.into())
    }
    pub fn run_as(_c: &WtsCred, _s: &str) -> Result<(), String> {
        Err("nur unter Windows".into())
    }
    pub fn as_user<R>(_c: Option<&WtsCred>, f: impl FnOnce() -> R) -> R {
        f()
    }
}

pub use imp::{as_user, run_as};


/// Gehört die Sitzungsnummer auf dem Server noch zu der Anmeldung, die `s` zeigt? Direkt vor jeder
/// Aktion fragen, die Liste kann alt sein.
pub fn still_same(server: &str, s: &WtsSession) -> Result<(), String> {
    if list_sessions(server)?.iter().any(|x| x.same_logon(s)) {
        return Ok(());
    }
    Err(t("Diese Sitzung gibt es so nicht mehr, es wurde nichts ausgeführt. Bitte aktualisieren.", "This session no longer exists as shown, nothing was done. Please refresh.").into())
}

/// Alle Sitzungen des Servers (ohne Listener).
pub fn list_sessions(server: &str) -> Result<Vec<WtsSession>, String> {
    imp::list(server)
}

pub fn logoff(server: &str, id: u32) -> Result<(), String> {
    imp::logoff(server, id)
}

pub fn disconnect(server: &str, id: u32) -> Result<(), String> {
    imp::disconnect(server, id)
}

pub fn send_message(server: &str, id: u32, title: &str, text: &str) -> Result<(), String> {
    imp::send_message(server, id, title, text)
}

/// Prozesse (PID, Name, Session) des Servers, optional nur einer Sitzung.
#[allow(dead_code)] // Schnittstelle für andere Module
pub fn processes(server: &str, session: Option<u32>) -> Vec<(u32, String, u32)> {
    imp::processes(server, session).unwrap_or_default()
}

/// Wie `processes`, aber mit Fehlermeldung.
pub fn processes_checked(server: &str, session: Option<u32>) -> Result<Vec<(u32, String, u32)>, String> {
    imp::processes(server, session)
}

pub fn kill_process(server: &str, pid: u32) -> Result<(), String> {
    imp::kill_process(server, pid)
}

/// Meldet den Benutzer auf dem Server ab. Gibt die Session-ID zurück.
/// Es muss genau eine Sitzung dieses Benutzers geben.
pub fn logoff_user(server: &str, user: &str) -> Result<u32, String> {
    let fail = || t("Abmelden war nicht erfolgreich", "Log off was not successful").to_string();
    let want = bare_user(user);
    if want.is_empty() {
        return Err(fail());
    }
    let list = list_sessions(server).map_err(|e| format!("{}: {e}", fail()))?;
    let hits: Vec<&WtsSession> = list.iter().filter(|s| bare_user(&s.user) == want).collect();
    if hits.len() != 1 {
        return Err(fail());
    }
    let id = hits[0].id;
    logoff(server, id).map_err(|e| format!("{}: {e}", fail()))?;
    Ok(id)
}

/// Sitzung spiegeln (Shadow über mstsc): nur ansehen oder steuern, steuern mit oder ohne Rückfrage
/// beim Benutzer. Ohne Rückfrage geht nur, wenn die Gruppenrichtlinie des Servers das erlaubt.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shadow {
    View,
    Control,
    ControlNoConsent,
}

/// Argumente für mstsc.exe, um die Sitzung `id` auf `server` zu spiegeln.
pub fn shadow_args(server: &str, id: u32, mode: Shadow) -> String {
    let mut a = format!("/v:{} /shadow:{}", server.trim(), id);
    if mode != Shadow::View {
        a.push_str(" /control");
    }
    if mode == Shadow::ControlNoConsent {
        a.push_str(" /noConsentPrompt");
    }
    a
}

/// Ziel für `msra /offerRA`: Server und Sitzung als `DOMÄNE\benutzer:id`. Passt die Angabe zu
/// keiner Sitzung, lässt Windows die Sitzung auswählen.
pub fn offer_ra_target(server: &str, domain: &str, user: &str, id: u32) -> String {
    let who = if domain.is_empty() { format!("{user}:{id}") } else { format!("{domain}\\{user}:{id}") };
    let who = if who.contains(char::is_whitespace) { format!("\"{who}\"") } else { who };
    format!("{} {}", server.trim(), who)
}

/// Dauer in Sekunden als "hh:mm:ss" (Stunden ohne Obergrenze), mit Tagen als "d.hh:mm:ss".
pub fn fmt_duration(secs: i64, with_days: bool) -> String {
    let s = secs.max(0);
    if with_days && s >= 86_400 {
        return format!("{}.{:02}:{:02}:{:02}", s / 86_400, (s % 86_400) / 3600, (s % 3600) / 60, s % 60);
    }
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Neu vergebene Nummer, anderer Benutzer oder neue Anmeldung: nicht mehr dieselbe Sitzung
    #[test]
    fn same_logon_needs_user_and_time() {
        let at = |v: i64| filetime_local(134_000_000_000_000_000 + v);
        let s = WtsSession { id: 3, user: "anna".into(), domain: "FIRMA".into(), logon_time: at(0), state: ST_ACTIVE, ..Default::default() };
        assert!(s.same_logon(&WtsSession { state: ST_DISCONNECTED, user: "Anna".into(), idle: Some(9), ..s.clone() }));
        assert!(!s.same_logon(&WtsSession { user: "bernd".into(), ..s.clone() }));
        assert!(!s.same_logon(&WtsSession { domain: "SRV1".into(), ..s.clone() }));
        assert!(!s.same_logon(&WtsSession { logon_time: at(10_000_000), ..s.clone() }));
        assert!(!s.same_logon(&WtsSession { id: 4, ..s.clone() }));
    }

    #[test]
    fn shadow_args_per_mode() {
        assert_eq!(shadow_args(" srv01 ", 12, Shadow::View), "/v:srv01 /shadow:12");
        assert_eq!(shadow_args("srv01", 12, Shadow::Control), "/v:srv01 /shadow:12 /control");
        assert_eq!(shadow_args("srv01", 12, Shadow::ControlNoConsent), "/v:srv01 /shadow:12 /control /noConsentPrompt");
    }

    #[test]
    fn offer_ra_target_names_session() {
        assert_eq!(offer_ra_target("10.0.0.5", "FIRMA", "anna", 16), "10.0.0.5 FIRMA\\anna:16");
        assert_eq!(offer_ra_target("srv01", "", "anna", 3), "srv01 anna:3");
        assert_eq!(offer_ra_target("srv01", "FIRMA", "anna maier", 3), "srv01 \"FIRMA\\anna maier:3\"");
    }
}
