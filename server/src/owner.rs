//! Wem ein Ordner gehört. Unter %ProgramData% darf jedes Konto des Rechners Ordner anlegen: was dort unter dem
//! früheren Namen liegt, nimmt der Server nur, wenn es niemand untergeschoben haben kann.

use std::path::Path;

/// Gehört `p` dem System, den Administratoren, dem Dienstkonto oder dem Konto, unter dem der Prozess
/// läuft? Bei einer Verknüpfung müssen sie selbst und ihr Ziel jemandem davon gehören.
pub fn trusted(p: &Path) -> bool {
    owned(p, false) && owned(p, true)
}

#[cfg(unix)]
fn owned(p: &Path, follow: bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    let meta = if follow { std::fs::metadata(p) } else { std::fs::symlink_metadata(p) };
    meta.is_ok_and(|m| m.uid() == 0 || m.uid() == unsafe { libc::geteuid() })
}

#[cfg(windows)]
fn owned(p: &Path, follow: bool) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{EqualSid, IsWellKnownSid, WinBuiltinAdministratorsSid, WinLocalServiceSid, WinLocalSystemSid, OWNER_SECURITY_INFORMATION};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL};

    let flags = FILE_FLAG_BACKUP_SEMANTICS | if follow { 0 } else { FILE_FLAG_OPEN_REPARSE_POINT };
    let Ok(f) = std::fs::OpenOptions::new().access_mode(READ_CONTROL).custom_flags(flags).open(p) else { return false };
    let me = process_user();
    unsafe {
        let (mut sid, mut sd) = (null_mut(), null_mut());
        if GetSecurityInfo(f.as_raw_handle(), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION, &mut sid, null_mut(), null_mut(), null_mut(), &mut sd) != ERROR_SUCCESS {
            return false;
        }
        let ok = !sid.is_null()
            && ([WinLocalSystemSid, WinBuiltinAdministratorsSid, WinLocalServiceSid].iter().any(|k| IsWellKnownSid(sid, *k) != 0)
                || me.as_ref().is_some_and(|m| EqualSid(sid, m.sid()) != 0));
        LocalFree(sd);
        ok
    }
}

/// `TOKEN_USER` des Prozesses; `u64`, damit die Zeiger darin richtig ausgerichtet liegen.
#[cfg(windows)]
struct TokenUserBuf(Vec<u64>);

#[cfg(windows)]
impl TokenUserBuf {
    fn sid(&self) -> windows_sys::Win32::Security::PSID {
        unsafe { (*(self.0.as_ptr() as *const windows_sys::Win32::Security::TOKEN_USER)).User.Sid }
    }
}

#[cfg(windows)]
fn process_user() -> Option<TokenUserBuf> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        // Eine SID hat höchstens 68 Bytes
        let mut buf = vec![0u64; 32];
        let mut len = 0;
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut len) != 0;
        CloseHandle(token);
        ok.then_some(TokenUserBuf(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eigenes und was dem System gehört zählt, ein fehlender Ordner nicht.
    #[test]
    fn own_and_system_folders() {
        let d = std::env::temp_dir().join(format!("remoteject-server-owner-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(trusted(&d));
        let _ = std::fs::remove_dir_all(&d);
        assert!(!trusted(&d));
        #[cfg(unix)]
        assert!(trusted(Path::new("/")));
        #[cfg(windows)]
        {
            assert!(trusted(Path::new(&std::env::var("ProgramData").unwrap())), "gehört dem System");
            // Gehört TrustedInstaller, also keinem der vier
            assert!(!trusted(Path::new(&std::env::var("SystemRoot").unwrap())));
        }
    }
}
