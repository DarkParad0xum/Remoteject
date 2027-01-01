//! Server ohne Dienst: an einem benannten Ereignis von Windows ist zu sehen, ob aus einem Ordner einer läuft, und darüber lässt er
//! sich anhalten. Es besteht so lange wie sein Prozess.

use std::io;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE};

/// Name für diesen Ordner, in jeder Schreibweise derselbe. `Global`: auch aus einer anderen Sitzung zu sehen.
fn name(folder: &Path) -> Vec<u16> {
    use sha2::Digest;
    let full = folder.canonicalize().unwrap_or_else(|_| folder.into()).to_string_lossy().to_lowercase();
    let hash: String = sha2::Sha256::digest(full.as_bytes()).iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("Global\\Remoteject-Server-{hash}").encode_utf16().chain([0]).collect()
}

/// Ein laufender Server.
pub struct Running(HANDLE);

// SAFETY: ein Handle von Windows gilt im ganzen Prozess.
unsafe impl Send for Running {}

/// Meldet den Server aus `folder` als laufend. `None`, wenn es das Ereignis schon gibt: dann läuft von dort einer, oder ein
/// anderes Konto hat den Namen belegt und könnte den Server darüber anhalten.
pub fn announce(folder: &Path) -> Option<Running> {
    // Wer gerade nachsieht, hält das Ereignis eines eben beendeten Servers einen Augenblick offen
    for _ in 0..10 {
        // SAFETY: der Name ist abgeschlossen und lebt bis zum Ende des Aufrufs, der Fehler gehört zu ihm.
        let (h, e) = unsafe { (CreateEventW(std::ptr::null(), 1, 0, name(folder).as_ptr()), GetLastError()) };
        if h.is_null() {
            return None;
        }
        let running = Running(h);
        if e != ERROR_ALREADY_EXISTS {
            return Some(running);
        }
        drop(running);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    None
}

impl Running {
    /// Wartet, bis ihn jemand anhalten will.
    pub fn wait(&self) {
        // SAFETY: das Handle gehört `self`.
        unsafe { WaitForSingleObject(self.0, INFINITE) };
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // SAFETY: das Handle gehört `self` und ist danach weg.
        unsafe { CloseHandle(self.0) };
    }
}

fn open(folder: &Path) -> Result<Running, u32> {
    // SAFETY: wie in `announce`; der Fehler gehört zum Aufruf davor.
    unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, 0, name(folder).as_ptr());
        if h.is_null() { Err(GetLastError()) } else { Ok(Running(h)) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Stopped,
    Running,
    /// Er läuft unter einem anderen Konto oder mit höheren Rechten und lässt sich von hier nicht anhalten.
    Foreign,
}

pub fn state(folder: &Path) -> State {
    match open(folder) {
        Ok(_) => State::Running,
        Err(ERROR_ACCESS_DENIED) => State::Foreign,
        Err(_) => State::Stopped,
    }
}

/// Bittet den Server aus `folder`, sich zu beenden. Er ist weg, sobald `state` das sagt.
pub fn ask_to_stop(folder: &Path) -> io::Result<()> {
    let h = open(folder).map_err(|e| io::Error::from_raw_os_error(e as i32))?;
    // SAFETY: das Handle lebt noch.
    if unsafe { SetEvent(h.0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_reaches_the_running_server() {
        let d = std::env::temp_dir().join(format!("remoteject-server-instance-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(state(&d), State::Stopped);
        assert!(ask_to_stop(&d).is_err());
        let running = announce(&d).unwrap();
        assert_eq!(state(Path::new(&d.display().to_string().to_uppercase())), State::Running, "andere Schreibweise");
        assert_eq!(state(&std::env::temp_dir()), State::Stopped, "anderer Ordner");
        assert!(announce(&d).is_none(), "nur einer je Ordner");
        let waiting = std::thread::spawn(move || running.wait());
        ask_to_stop(&d).unwrap();
        waiting.join().unwrap();
        assert_eq!(state(&d), State::Stopped);
        let _ = std::fs::remove_dir_all(&d);
    }
}
