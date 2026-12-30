//! Schlüsseldatei für ssh.exe aus den Anmeldedaten. Ein OpenSSH-Schlüssel als Pfad geht
//! unverändert an `-i`. PuTTY-Schlüssel (`.ppk`, Pfad oder eingebettet) kann ssh.exe nicht lesen:
//! sie werden mit `ssh-key` gelesen (verschlüsselte mit dem hinterlegten Kennwort als Passphrase)
//! und im OpenSSH-Format in eine Temp-Datei geschrieben, verschlüsselt mit einer zufälligen
//! Einmal-Passphrase ([`KeyFile::passphrase`], beantwortet die Frage von ssh über Askpass). Ein
//! eingebetteter OpenSSH-Schlüssel ebenso; ist er schon verschlüsselt, kommt er unverändert in die
//! Temp-Datei und die Passphrase bleibt das hinterlegte Kennwort. Jede Temp-Datei bekommt eine
//! geschützte DACL nur für den eigenen Benutzer, sonst verweigert ssh.exe sie ("UNPROTECTED
//! PRIVATE KEY FILE"), und verschwindet mit dem [`KeyFile`].
//!
//! Ob ein Schlüssel `.ppk` ist, sagt sein Inhalt (`PuTTY-User-Key-File-`), nicht die Endung: so
//! gilt die leere Endung eingebetteter Schlüssel als `.ppk` (wie `proto_other::ssh_key_path`), ein
//! eingebettetes `id_ed25519` ohne Endung bleibt trotzdem OpenSSH.

use crate::i18n::{t, tf};
use crate::model::CredentialExtra;
use crate::vnc::askpass::{own_sid, OwnerOnly};
use crate::winutil::wide;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{LocalFree, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_TEMPORARY, READ_CONTROL};
use zeroize::Zeroizing;

const PPK_HEADER: &[u8] = b"PuTTY-User-Key-File-";
/// Runden von bcrypt-pbkdf für die Einmal-Passphrase. Sie ist zufällig (192 Bit), die Runden
/// schützen sie nicht, sie kosten ssh nur Zeit beim Anmelden.
const SEAL_ROUNDS: u32 = 16;

/// Schlüsseldatei für `ssh.exe -i`. Eine temporäre Datei (umgewandelt oder aus der Datenbank)
/// verschwindet mit diesem Wert.
pub struct KeyFile {
    path: PathBuf,
    temp: bool,
    /// Antwort auf die Frage von ssh nach der Passphrase dieser Datei
    passphrase: Zeroizing<String>,
}

impl KeyFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Temp-Datei, die nur für diese Anmeldung besteht
    pub fn is_temp(&self) -> bool {
        self.temp
    }

    /// Passphrase für ssh: die Einmal-Passphrase einer selbst verschlüsselten Temp-Datei, sonst das
    /// hinterlegte Kennwort. Steht nie in Meldungen.
    pub fn passphrase(&self) -> Zeroizing<String> {
        self.passphrase.clone()
    }
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        if self.temp {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Schlüssel für ssh.exe, `None` ohne Schlüssel. `passphrase` ist das hinterlegte Kennwort: es
/// entschlüsselt eine verschlüsselte `.ppk`, und für einen schon verschlüsselten OpenSSH-Schlüssel
/// ist es die Passphrase für ssh. Es steht nie im Fehlertext.
pub fn key_for_ssh(extra: &CredentialExtra, passphrase: &str) -> Result<Option<KeyFile>, String> {
    let stored = || Zeroizing::new(passphrase.to_string());
    if extra.ssh_key_embedded {
        if extra.ssh_key_data.is_empty() {
            return Ok(None);
        }
        let name = if extra.ssh_key.is_empty() { extra.ssh_key_ext.as_str() } else { extra.ssh_key.as_str() };
        let Some(bytes) = crate::app::base64_decode(&extra.ssh_key_data).map(Zeroizing::new) else {
            return Err(tf("Der in der Datenbank abgelegte SSH-Schlüssel {} ist beschädigt.", "The SSH key {} stored in the database is damaged.", &[name]));
        };
        if is_ppk(&bytes) {
            return seal(&from_ppk(&bytes, passphrase, name)?).map(Some);
        }
        let data = lf(bytes);
        return match ssh_key::PrivateKey::from_openssh(&*data) {
            Ok(k) if !k.is_encrypted() => seal(&k).map(Some),
            // Schon verschlüsselt, oder ein Format, das nur ssh.exe liest (PEM): unverändert
            _ => {
                let mut k = write_private(&data)?;
                k.passphrase = stored();
                Ok(Some(k))
            }
        };
    }
    let f = extra.ssh_key.trim().trim_matches('"');
    if f.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(crate::vnc::ssh::key_path(f));
    let unreadable = |e: std::io::Error| tf("Die Schlüsseldatei {} lässt sich nicht lesen: {}", "The key file {} cannot be read: {}", &[f, &e.to_string()]);
    let mut head = [0u8; 64];
    let n = std::fs::File::open(&path).and_then(|mut h| h.read(&mut head)).map_err(unreadable)?;
    if !is_ppk(&head[..n]) {
        return Ok(Some(KeyFile { path, temp: false, passphrase: stored() }));
    }
    let bytes = Zeroizing::new(std::fs::read(&path).map_err(unreadable)?);
    seal(&from_ppk(&bytes, passphrase, f)?).map(Some)
}

/// Schreibt `key` verschlüsselt mit einer zufälligen Einmal-Passphrase in eine Temp-Datei: so steht
/// der Schlüssel nie im Klartext auf dem Datenträger.
fn seal(key: &ssh_key::PrivateKey) -> Result<KeyFile, String> {
    use rand::RngCore;
    use std::fmt::Write as _;
    let failed = |e: ssh_key::Error| tf("Der Schlüssel lässt sich für ssh.exe nicht verschlüsseln ({}).", "The key cannot be encrypted for ssh.exe ({}).", &[&e.to_string()]);
    let mut rng = rand::rngs::OsRng;
    let mut secret = Zeroizing::new([0u8; 24]);
    rng.fill_bytes(&mut *secret);
    // Hex, ohne Zwischentexte, die ungelöscht im Speicher blieben
    let mut pass = Zeroizing::new(String::with_capacity(2 * secret.len()));
    for b in secret.iter() {
        let _ = write!(pass, "{b:02x}");
    }
    let mut salt = vec![0u8; 16];
    rng.fill_bytes(&mut salt);
    let kdf = ssh_key::Kdf::Bcrypt { salt, rounds: SEAL_ROUNDS };
    let sealed = key.encrypt_with(ssh_key::Cipher::Aes256Ctr, kdf, rng.next_u32(), pass.as_bytes()).map_err(failed)?;
    let text = sealed.to_openssh(ssh_key::LineEnding::LF).map_err(failed)?;
    let mut k = write_private(text.as_bytes())?;
    k.passphrase = pass;
    Ok(k)
}

fn is_ppk(data: &[u8]) -> bool {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    data.trim_ascii_start().starts_with(PPK_HEADER)
}

/// Zeilenenden eines Schlüssels in PEM-Form als LF, wie ssh-keygen sie schreibt
fn lf(data: Zeroizing<Vec<u8>>) -> Zeroizing<Vec<u8>> {
    if !data.starts_with(b"-----BEGIN ") || !data.contains(&b'\r') {
        return data;
    }
    Zeroizing::new(data.iter().copied().filter(|b| *b != b'\r').collect())
}

/// `.ppk` lesen, verschlüsselte mit dem hinterlegten Kennwort.
fn from_ppk(data: &[u8], passphrase: &str, name: &str) -> Result<ssh_key::PrivateKey, String> {
    let hint = t(
        "In PuTTYgen über \"Conversions > Export OpenSSH key\" umwandeln und diese Datei wählen, oder PuTTY als Programm für diese Verbindung wählen.",
        "Convert it in PuTTYgen via \"Conversions > Export OpenSSH key\" and choose that file, or choose PuTTY as the program for this connection.",
    );
    let Ok(text) = std::str::from_utf8(data).map(|s| s.trim_start_matches('\u{feff}').trim_start()) else {
        return Err(format!("{} {hint}", tf("Der PuTTY-Schlüssel {} lässt sich nicht lesen.", "The PuTTY key {} cannot be read.", &[name])));
    };
    let encrypted = text.lines().any(|l| l.strip_prefix("Encryption: ").is_some_and(|v| v.trim() != "none"));
    let pass = (encrypted && !passphrase.is_empty()).then(|| passphrase.to_string());
    match ssh_key::PrivateKey::from_ppk(text, pass) {
        Ok(k) => Ok(k),
        Err(_) if encrypted && passphrase.is_empty() => Err(format!(
            "{} {hint}",
            tf(
                "Der PuTTY-Schlüssel {} ist mit einer Passphrase geschützt, in den Anmeldedaten ist aber kein Kennwort hinterlegt.",
                "The PuTTY key {} is protected by a passphrase, but the credentials hold no password.",
                &[name]
            )
        )),
        // Fehler aus dem Entschlüsseln nennen keine Einzelheiten: falsche Passphrase und fremdes
        // Format sehen gleich aus
        Err(_) if encrypted => Err(format!(
            "{} {hint}",
            tf(
                "Der PuTTY-Schlüssel {} lässt sich mit dem hinterlegten Kennwort nicht entschlüsseln (Passphrase falsch oder Format nicht unterstützt).",
                "The PuTTY key {} cannot be decrypted with the stored password (wrong passphrase or unsupported format).",
                &[name]
            )
        )),
        Err(e) => Err(format!("{} {hint}", tf("Der PuTTY-Schlüssel {} lässt sich nicht lesen ({}).", "The PuTTY key {} cannot be read ({}).", &[name, &e.to_string()]))),
    }
}

/// Temp-Datei nur für den eigenen Benutzer: im Temp-Ordner des Programms, und wo sich die DACL dort
/// nicht setzen lässt (Netzlaufwerk, FAT), im Temp-Ordner des Benutzers.
fn write_private(data: &[u8]) -> Result<KeyFile, String> {
    sweep_once();
    write_private_in(&[crate::winutil::temp_dir(), std::env::temp_dir()], data)
}

const PREFIX: &str = "rdpm-key-";

/// Wie `write_private`, mit Endung und ohne `KeyFile`: löschen muss der Aufrufer. Für PuTTY und
/// ssh.exe im Konsolenfenster.
pub fn private_temp(data: &[u8], ext: &str) -> Result<PathBuf, String> {
    let mut f = write_private(data)?;
    let to = f.path.with_extension(ext);
    std::fs::rename(&f.path, &to).map_err(|e| e.to_string())?;
    f.temp = false;
    Ok(to)
}

/// Reste nach einem Absturz einmal je Programmlauf wegräumen, beim Programmstart (`main`, im
/// Hintergrund) und spätestens vor dem ersten neuen Schlüssel: nur im Temp-Ordner des Programms und
/// nur, was älter ist als dieser Prozess. Je Datenordner läuft eine Instanz, ältere Schlüssel
/// gehören also zu keiner laufenden Sitzung.
pub fn sweep_once() {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        if let Some(start) = process_start() {
            sweep(&crate::winutil::temp_dir(), start);
        }
    });
}

/// Löscht `rdpm-key-*` in `dir`, die vor `before` zuletzt geschrieben wurden. Gibt die Zahl zurück.
pub(crate) fn sweep(dir: &Path, before: std::time::SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for e in entries.flatten() {
        let old = e.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()).is_some_and(|t| t < before);
        if old && e.file_name().to_str().is_some_and(|s| s.starts_with(PREFIX)) && std::fs::remove_file(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

/// Startzeit dieses Prozesses
fn process_start() -> Option<std::time::SystemTime> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero(), zero(), zero(), zero());
    // SAFETY: Pseudo-Handle des eigenen Prozesses, vier eigene Ausgabewerte
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    // FILETIME: 100 ns seit 1601
    let ticks = (u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime)).checked_sub(116_444_736_000_000_000)?;
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(ticks.saturating_mul(100)))
}

fn write_private_in(dirs: &[PathBuf], data: &[u8]) -> Result<KeyFile, String> {
    let mut last = None;
    for dir in dirs {
        match write_in(dir, data) {
            Ok(path) => return Ok(KeyFile { path, temp: true, passphrase: Zeroizing::default() }),
            Err(e) => last = Some(e),
        }
    }
    let e = last.map(|e| e.to_string()).unwrap_or_default();
    Err(tf("Die Schlüsseldatei für ssh.exe lässt sich nicht anlegen: {}", "The key file for ssh.exe cannot be created: {}", &[&e]))
}

/// Legt die Datei gleich mit der geschützten DACL an (kein Moment, in dem andere sie lesen
/// könnten).
fn write_in(dir: &Path, data: &[u8]) -> std::io::Result<PathBuf> {
    write_in_checked(dir, data, is_private)
}

/// Wie [`write_in`], `check` prüft die noch leere Datei. Erst prüfen, dann schreiben: wo die DACL
/// nicht hält (FAT/exFAT, manche Freigaben), darf der Schlüssel gar nicht erst auf den Datenträger
/// oder über das Netz, Löschen gäbe die Blöcke nicht sicher frei.
fn write_in_checked(dir: &Path, data: &[u8], check: impl Fn(&std::fs::File, &str) -> bool) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let sid = own_sid()?;
    let sd = OwnerOnly::from_sddl(&format!("D:P(A;;FA;;;{sid})"))?;
    let expected = sd_text(sd.0).ok_or_else(std::io::Error::last_os_error)?;
    let path = dir.join(format!("{PREFIX}{}", uuid::Uuid::new_v4().simple()));
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: 0 };
    let name = wide(&path.display().to_string());
    // SAFETY: nullterminierter Name, `sa` und der Deskriptor leben über den Aufruf; das Handle
    // gehört danach nur der Datei
    let h = unsafe { CreateFileW(name.as_ptr(), GENERIC_WRITE | READ_CONTROL, 0, &sa, CREATE_NEW, FILE_ATTRIBUTE_TEMPORARY, std::ptr::null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: gültiges, eigenes Handle aus CreateFileW
    let mut file = unsafe { std::fs::File::from_raw_handle(h as _) };
    if !check(&file, &expected) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(std::io::Error::other(t("Die Datei lässt sich dort nicht nur für den eigenen Benutzer schützen.", "The file cannot be restricted to the own user there.")));
    }
    if let Err(e) = file.write_all(data).and_then(|_| file.flush()) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

/// Hat die offene Datei genau die erwartete geschützte DACL? Liest sie über das Handle
/// (`GetSecurityInfo`, braucht `READ_CONTROL`).
fn is_private(file: &std::fs::File, expected: &str) -> bool {
    use std::ptr::null_mut as no;
    let mut sd: PSECURITY_DESCRIPTOR = no();
    // SAFETY: gültiges Handle, das `file` gehört; der Deskriptor geht mit LocalFree zurück
    unsafe {
        if GetSecurityInfo(file.as_raw_handle() as HANDLE, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, no(), no(), no(), no(), &mut sd) != 0 {
            return false;
        }
        let text = sd_text(sd);
        LocalFree(sd as _);
        text.is_some_and(|d| same_dacl(&d, expected))
    }
}

/// Geschützt (`P`) und genau dieselben Einträge. Kennzeichen wie `AI` setzt Windows selbst.
fn same_dacl(found: &str, expected: &str) -> bool {
    let split = |s: &str| s.strip_prefix("D:").and_then(|s| s.find('(').map(|i| (s[..i].to_string(), s[i..].to_string())));
    match (split(found), split(expected)) {
        (Some((flags, aces)), Some((_, want))) => flags.contains('P') && aces == want,
        _ => false,
    }
}

/// DACL einer Datei als SDDL, über `GetNamedSecurityInfoW` (Prüfung von außen in den Tests).
#[cfg(test)]
fn file_dacl(path: &Path) -> Option<String> {
    use windows_sys::Win32::Security::Authorization::GetNamedSecurityInfoW;
    let name = wide(&path.display().to_string());
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    use std::ptr::null_mut as no;
    // SAFETY: nullterminierter Name; der Deskriptor geht mit LocalFree zurück
    unsafe {
        if GetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, no(), no(), no(), no(), &mut sd) != 0 {
            return None;
        }
        let text = sd_text(sd);
        LocalFree(sd as _);
        text
    }
}

/// DACL eines Deskriptors als SDDL.
fn sd_text(sd: PSECURITY_DESCRIPTOR) -> Option<String> {
    let (mut text, mut n) = (std::ptr::null_mut(), 0u32);
    // SAFETY: gültiger Deskriptor; den Text legt Windows an, er geht mit LocalFree zurück
    unsafe {
        if ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, &mut n) == 0 {
            return None;
        }
        let len = (0..).take_while(|i| *text.add(*i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text as _);
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    //! Testschlüssel in `testkeys/`: Wegwerfschlüssel nur für diese Tests, erzeugt mit
    //! `python -I src/term/testkeys/make_testkeys.py src/term/testkeys` (ohne Fenster, PuTTYgen
    //! kennt unter Windows keine reine Befehlszeile). Passphrase der `-pass.ppk`: `test-pass-1`.

    use super::*;
    use ssh_key::PrivateKey;
    use std::sync::MutexGuard;

    const PASS: &str = "test-pass-1";

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("term").join("testkeys").join(name)
    }

    /// Eigener Datenordner, damit die Temp-Dateien an bekannter Stelle liegen
    fn data_dir(name: &str) -> (MutexGuard<'static, ()>, PathBuf) {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-term-key-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &dir);
        (g, dir)
    }

    fn by_path(name: &str) -> CredentialExtra {
        CredentialExtra { ssh_key: fixture(name).display().to_string(), ..Default::default() }
    }

    fn embedded(name: &str, ext: &str) -> CredentialExtra {
        let bytes = std::fs::read(fixture(name)).unwrap();
        CredentialExtra { ssh_key_embedded: true, ssh_key_data: crate::app::base64_encode(&bytes), ssh_key_ext: ext.into(), ssh_key: name.into(), ..Default::default() }
    }

    /// Öffentlicher Teil eines OpenSSH-Schlüssels ohne Kommentar
    fn public(path: &Path) -> ssh_key::public::KeyData {
        let k = PrivateKey::from_openssh(std::fs::read_to_string(path).unwrap()).unwrap();
        k.public_key().key_data().clone()
    }

    fn converted(extra: &CredentialExtra, pass: &str, typ: &str) -> KeyFile {
        let k = key_for_ssh(extra, pass).unwrap().expect("Schlüssel");
        assert!(k.temp);
        let text = std::fs::read_to_string(k.path()).unwrap();
        assert!(text.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"), "kein OpenSSH-Format ({typ})");
        assert!(public(k.path()) == public(&fixture(&format!("{typ}.openssh"))), "anderes Schlüsselpaar ({typ})");
        assert_sealed(&k, pass);
        k
    }

    /// Die Temp-Datei ist mit einer Einmal-Passphrase verschlüsselt: zufällig, nicht das
    /// hinterlegte Kennwort, und sie entschlüsselt genau diesen Schlüssel
    fn assert_sealed(k: &KeyFile, stored: &str) {
        let on_disk = PrivateKey::from_openssh(std::fs::read_to_string(k.path()).unwrap()).unwrap();
        assert!(on_disk.is_encrypted(), "Temp-Datei im Klartext");
        let pass = k.passphrase();
        assert!(pass.len() == 48 && pass.bytes().all(|b| b.is_ascii_hexdigit()), "Einmal-Passphrase hat eine andere Form");
        assert!(pass.as_str() != stored);
        let open = on_disk.decrypt(pass.as_bytes()).expect("Einmal-Passphrase entschlüsselt");
        assert!(!open.is_encrypted() && open.public_key().key_data() == on_disk.public_key().key_data());
    }

    /// Reste nach einem Absturz: nur `rdpm-key-*`, nur ältere als der Prozess, nur in diesem Ordner
    #[test]
    fn stale_keys_are_swept() {
        let dir = std::env::temp_dir().join(format!("rdpm-term-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("unter")).unwrap();
        let start = process_start().expect("Startzeit");
        assert!(start <= std::time::SystemTime::now() && start > std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 3600));
        let old = start - std::time::Duration::from_secs(3600);
        let file = |name: &str, at: Option<std::time::SystemTime>| {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            if let Some(at) = at {
                std::fs::File::options().write(true).open(&p).unwrap().set_modified(at).unwrap();
            }
            p
        };
        let stale = file("rdpm-key-alt", Some(old));
        let fresh = file("rdpm-key-neu", None);
        let other = file("fremd-alt", Some(old));
        let nested = file("unter/rdpm-key-tief", Some(old));
        assert_eq!(sweep(&dir, start), 1);
        assert!(!stale.exists() && fresh.exists() && other.exists() && nested.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_key_is_none() {
        assert!(key_for_ssh(&CredentialExtra::default(), "").unwrap().is_none());
        let e = CredentialExtra { ssh_key_embedded: true, ..Default::default() };
        assert!(key_for_ssh(&e, "").unwrap().is_none());
    }

    #[test]
    fn ppk_unencrypted_becomes_openssh() {
        let (_g, dir) = data_dir("plain");
        for typ in ["ed25519", "rsa"] {
            let k = converted(&by_path(&format!("{typ}.ppk")), "", typ);
            assert!(k.path().starts_with(dir.join("Temp")), "im Temp-Ordner des Programms");
            // eingebettet: leere Endung heißt .ppk
            converted(&embedded(&format!("{typ}.ppk"), ""), "", typ);
            converted(&embedded(&format!("{typ}.ppk"), ".ppk"), "", typ);
            // ein hinterlegtes Kennwort stört einen unverschlüsselten Schlüssel nicht
            converted(&by_path(&format!("{typ}.ppk")), "irgendwas", typ);
        }
    }

    #[test]
    fn ppk_with_passphrase() {
        let (_g, _dir) = data_dir("pass");
        for typ in ["ed25519", "rsa"] {
            let name = format!("{typ}-pass.ppk");
            converted(&by_path(&name), PASS, typ);
            converted(&embedded(&name, ""), PASS, typ);
            for wrong in ["falsch-geheim-7", ""] {
                let e = key_for_ssh(&by_path(&name), wrong).err().expect("falsche Passphrase muss scheitern");
                assert!(e.contains("PuTTYgen") && e.contains("PuTTY"), "Hinweis auf PuTTYgen und PuTTY: {e}");
                assert!(wrong.is_empty() || !e.contains(wrong), "Passphrase im Fehlertext");
                assert!(!e.contains(PASS));
            }
        }
        let left: Vec<_> = std::fs::read_dir(_dir.join("Temp")).map(|d| d.flatten().collect()).unwrap_or_default();
        assert!(left.is_empty(), "nach Fehlern bleibt keine Datei liegen");
    }

    #[test]
    fn openssh_path_used_as_is() {
        let (_g, _dir) = data_dir("asis");
        let path = fixture("ed25519.openssh");
        let k = key_for_ssh(&CredentialExtra { ssh_key: path.display().to_string(), ..Default::default() }, PASS).unwrap().unwrap();
        assert!(!k.temp);
        assert_eq!(k.path(), path);
        drop(k);
        assert!(path.is_file(), "eigene Datei des Benutzers bleibt");
        let missing = fixture("gibt-es-nicht.ppk");
        assert!(key_for_ssh(&CredentialExtra { ssh_key: missing.display().to_string(), ..Default::default() }, "").is_err());
    }

    #[test]
    fn embedded_openssh_is_temp() {
        let (_g, _dir) = data_dir("embossh");
        // aus einer Datei ohne Endung (id_ed25519) eingebettet: Endung leer, Inhalt OpenSSH
        for ext in ["", ".pem"] {
            let k = key_for_ssh(&embedded("ed25519.openssh", ext), "irgendwas").unwrap().unwrap();
            assert!(k.temp);
            assert!(public(k.path()) == public(&fixture("ed25519.openssh")));
            assert!(file_dacl(k.path()).is_some_and(|d| d.starts_with("D:P")));
            assert_sealed(&k, "irgendwas");
        }
    }

    /// Mit `PASS` verschlüsselter OpenSSH-Schlüssel (aus `ed25519.openssh`)
    fn encrypted_openssh() -> Zeroizing<String> {
        let k = PrivateKey::from_openssh(std::fs::read_to_string(fixture("ed25519.openssh")).unwrap()).unwrap();
        let kdf = ssh_key::Kdf::Bcrypt { salt: vec![7u8; 16], rounds: 4 };
        k.encrypt_with(ssh_key::Cipher::Aes256Ctr, kdf, 42, PASS).unwrap().to_openssh(ssh_key::LineEnding::LF).unwrap()
    }

    /// Schon verschlüsselt: eingebettet unverändert in die Temp-Datei, als Pfad gar keine; die
    /// Passphrase für ssh ist das hinterlegte Kennwort
    #[test]
    fn encrypted_openssh_used_as_is() {
        let (_g, dir) = data_dir("encossh");
        let text = encrypted_openssh();
        let extra = CredentialExtra { ssh_key_embedded: true, ssh_key_data: crate::app::base64_encode(text.as_bytes()), ssh_key: "id_ed25519".into(), ..Default::default() };
        let k = key_for_ssh(&extra, PASS).unwrap().unwrap();
        assert!(k.temp);
        assert_eq!(std::fs::read_to_string(k.path()).unwrap(), text.as_str(), "unverändert");
        assert_eq!(k.passphrase().as_str(), PASS);
        let path = dir.join("id_verschluesselt");
        std::fs::write(&path, text.as_bytes()).unwrap();
        let k = key_for_ssh(&CredentialExtra { ssh_key: path.display().to_string(), ..Default::default() }, PASS).unwrap().unwrap();
        assert!(!k.temp && k.path() == path);
        assert_eq!(k.passphrase().as_str(), PASS);
    }

    #[test]
    fn temp_key_is_private() {
        let (_g, _dir) = data_dir("dacl");
        let k = key_for_ssh(&by_path("ed25519.ppk"), "").unwrap().unwrap();
        let dacl = file_dacl(k.path()).expect("DACL lesbar");
        let own = crate::vnc::askpass::own_sid().unwrap();
        let expected = crate::vnc::askpass::OwnerOnly::from_sddl(&format!("D:P(A;;FA;;;{own})")).unwrap();
        let expected = sd_text(expected.0).unwrap();
        let ace = |s: &str| s[s.find('(').unwrap()..].to_string();
        assert!(dacl.starts_with("D:P") && dacl.matches('(').count() == 1, "{dacl}");
        assert_eq!(ace(&dacl), ace(&expected), "nur der eigene Benutzer");
    }

    #[test]
    fn temp_key_removed_on_drop() {
        let (_g, _dir) = data_dir("drop");
        let k = key_for_ssh(&by_path("rsa.ppk"), "").unwrap().unwrap();
        let p = k.path().to_path_buf();
        assert!(p.is_file());
        drop(k);
        assert!(!p.exists());
    }

    #[test]
    fn falls_back_when_dir_unusable() {
        let (_g, dir) = data_dir("fallback");
        // eine Datei, wo der Ordner sein müsste: dort lässt sich nichts anlegen
        let blocked = dir.join("blockiert");
        std::fs::write(&blocked, b"x").unwrap();
        let second = dir.join("zweiter");
        let k = write_private_in(&[blocked.join("Temp"), second.clone()], b"inhalt").unwrap();
        assert!(k.path().starts_with(&second) && k.temp);
        assert_eq!(std::fs::read(k.path()).unwrap(), b"inhalt");
        assert!(write_private_in(&[blocked.join("Temp")], b"inhalt").is_err());
    }

    #[test]
    fn same_dacl_needs_protection_and_same_entries() {
        let want = "D:P(A;;FA;;;S-1-5-21-1)";
        assert!(same_dacl(want, want));
        assert!(same_dacl("D:PAI(A;;FA;;;S-1-5-21-1)", want), "AI setzt Windows selbst");
        assert!(!same_dacl("D:AI(A;;FA;;;S-1-5-21-1)", want), "nicht geschützt");
        assert!(!same_dacl("D:P(A;;FA;;;S-1-5-21-1)(A;;FA;;;SY)", want), "weiterer Eintrag");
        assert!(!same_dacl("D:P(A;;FA;;;S-1-5-21-2)", want), "anderer Benutzer");
        assert!(!same_dacl("D:NO_ACCESS_CONTROL", want) && !same_dacl("", want));
    }

    #[test]
    fn private_check_rejects_inherited_rights() {
        let (_g, dir) = data_dir("check");
        let own = crate::vnc::askpass::own_sid().unwrap();
        let expected = sd_text(crate::vnc::askpass::OwnerOnly::from_sddl(&format!("D:P(A;;FA;;;{own})")).unwrap().0).unwrap();
        // gewöhnliche Datei: Rechte vom Ordner geerbt
        let plain = dir.join("geerbt");
        std::fs::write(&plain, b"").unwrap();
        assert!(!is_private(&std::fs::File::open(&plain).unwrap(), &expected));
        let k = write_private_in(&[dir.join("Temp")], b"x").unwrap();
        assert!(is_private(&std::fs::File::open(k.path()).unwrap(), &expected));
    }

    /// Hält die DACL nicht, landet nichts vom Schlüssel im Ordner: geprüft wird die leere Datei
    #[test]
    fn nothing_written_when_dacl_does_not_stick() {
        let (_g, dir) = data_dir("nostick");
        let target = dir.join("Temp");
        let seen = std::cell::Cell::new(None);
        let r = write_in_checked(&target, b"geheim", |f, _| {
            seen.set(Some(f.metadata().unwrap().len()));
            false
        });
        assert!(r.is_err());
        assert_eq!(seen.get(), Some(0), "Prüfung vor dem Schreiben");
        assert!(std::fs::read_dir(&target).unwrap().next().is_none(), "keine Datei bleibt liegen");
        let p = write_in_checked(&target, b"geheim", |f, _| f.metadata().unwrap().len() == 0).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"geheim");
        let _ = std::fs::remove_file(p);
    }

    /// Das echte ssh-keygen prüft dieselben Rechte wie ssh.exe ("UNPROTECTED PRIVATE KEY FILE"),
    /// bevor es nach der Passphrase fragt. Die Einmal-Passphrase kommt nicht in die Befehlszeile:
    /// die Frage geht an ein Askpass, das es nicht gibt, so scheitert es danach an ihr, nicht an den
    /// Rechten (ohne Askpass wartete es auf eine Konsole).
    #[test]
    fn ssh_keygen_accepts_temp_key() {
        use std::os::windows::process::CommandExt;
        let Some(ssh) = crate::tabs::requirements::ssh_path() else { return };
        let keygen = Path::new(&ssh).with_file_name("ssh-keygen.exe");
        if !keygen.is_file() {
            return;
        }
        let (_g, _dir) = data_dir("keygen");
        for typ in ["ed25519", "rsa"] {
            let k = key_for_ssh(&by_path(&format!("{typ}-pass.ppk")), PASS).unwrap().unwrap();
            let mut child = std::process::Command::new(&keygen)
                .arg("-y")
                .arg("-f")
                .arg(k.path())
                .env("SSH_ASKPASS_REQUIRE", "force")
                .env("SSH_ASKPASS", _dir.join("gibt-es-nicht.exe"))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .creation_flags(0x0800_0000)
                .spawn()
                .unwrap();
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while child.try_wait().unwrap().is_none() {
                if std::time::Instant::now() > until {
                    let _ = child.kill();
                    panic!("ssh-keygen wartet ({typ})");
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let out = child.wait_with_output().unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!err.contains("UNPROTECTED") && !err.contains("bad permissions"), "ssh-keygen lehnt die Rechte ab ({typ}): {err}");
            assert!(!out.status.success() && out.stdout.is_empty(), "ohne Passphrase lesbar ({typ})");
            assert!(err.contains("passphrase"), "scheitert an etwas anderem als der Passphrase ({typ}): {err}");
        }
    }
}
