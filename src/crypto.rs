//! DPAPI (CryptProtectData), an das Windows-Benutzerkonto dieses PCs gebunden. Grundlage für
//! "Auf diesem PC merken" (`dbfile::remember`). Beide Aufrufe mit `CRYPTPROTECT_UI_FORBIDDEN`:
//! nie ein Windows-Dialog, lieber ein Fehler.

#[cfg(windows)]
pub fn dpapi_protect(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    unsafe {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        if CryptProtectData(&input, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as _);
        Some(v)
    }
}

/// Entpackt einen DPAPI-Blob. Der Klartextpuffer von Windows wird vor dem Freigeben genullt,
/// die Kopie gehört dem Aufrufer (der sie ebenso nullt).
#[cfg(windows)]
pub fn dpapi_unprotect(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    unsafe {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        if CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        LocalFree(out.pbData as _);
        Some(v)
    }
}

#[cfg(not(windows))]
pub fn dpapi_protect(_data: &[u8]) -> Option<Vec<u8>> {
    None
}
#[cfg(not(windows))]
pub fn dpapi_unprotect(_data: &[u8]) -> Option<Vec<u8>> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip() {
        let s = dpapi_protect(b"P@ssw0rd").expect("DPAPI");
        assert!(!s.windows(8).any(|w| w == b"P@ssw0rd"));
        assert_eq!(dpapi_unprotect(&s).as_deref(), Some(&b"P@ssw0rd"[..]));
        assert_eq!(dpapi_unprotect(b"kaputt"), None, "kaputte Daten");
    }
}
