//! Dateisystem hinter einer Schnittstelle, damit Tests ohne echten Ordner laufen, und sicheres
//! Schreiben mehrerer Dateien: alles oder nichts.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use zeroize::Zeroizing;

/// Eine Datei im Ordner
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub name: String,
    pub modified: Option<SystemTime>,
    pub len: u64,
}

pub trait KeyFs: Send + Sync {
    /// Nur Dateien direkt im Ordner. `NotFound`, wenn der Ordner fehlt.
    fn list(&self, dir: &Path) -> io::Result<Vec<FileInfo>>;
    /// Höchstens `max` Bytes vom Anfang
    fn read_head(&self, path: &Path, max: usize) -> io::Result<Vec<u8>>;
    fn create_dir(&self, dir: &Path) -> io::Result<()>;
    /// Neue Datei, nie eine vorhandene überschreiben; auf die Platte geschrieben, bevor es zurückgeht
    /// mit den Zugriffsrechten von `like`, wenn es das gibt.
    fn write_new(&self, path: &Path, data: &[u8], like: &Path) -> io::Result<()>;
    /// `from` ersetzt `to`, auch wenn es `to` schon gibt
    fn replace(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove(&self, path: &Path) -> io::Result<()>;
    /// Ohne Beachtung der Groß- und Kleinschreibung, wie Windows
    fn exists(&self, path: &Path) -> bool;
    /// Dürfen Jeder, Benutzer oder Authentifizierte Benutzer lesen? `None`: Rechte nicht lesbar.
    fn others_can_read(&self, path: &Path) -> Option<bool>;
    /// In den Papierkorb, alle in einem Gang. `Err`: was danach noch da ist.
    fn recycle(&self, paths: &[PathBuf]) -> Result<(), Vec<PathBuf>>;
    /// Gibt es am Ort von `path` einen Papierkorb? Auf Freigaben und Wechseldatenträgern nicht, dort
    /// löscht `recycle` endgültig.
    fn has_recycle_bin(&self, path: &Path) -> bool;
}

/// Ein Schritt beim Schreiben
pub enum FileOp {
    /// Zugriffsrechte wie die Datei, die ersetzt wird; gibt es noch keine, wie `like` (Umbenennen, neue
    /// `.ppk`), ohne `like` wie der Ordner
    Write { path: PathBuf, data: Zeroizing<Vec<u8>>, like: Option<PathBuf> },
    Remove(PathBuf),
}

impl FileOp {
    fn target(&self) -> &Path {
        match self {
            FileOp::Write { path, .. } | FileOp::Remove(path) => path,
        }
    }
}

/// `<pfad>` mit angehängter Endung, etwa `id_x.keys-new`
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Was beim Ersetzen schon passiert ist, für den Rückfall
enum Done {
    /// Ziel nach `<ziel>.keys-old` gesichert
    Backed(PathBuf),
    /// Neue Datei liegt am Ziel
    Placed(PathBuf),
}

/// Schreibt und entfernt alle Dateien oder keine. Erst entstehen alle `<ziel>.keys-new`, dann
/// wird je Ziel das alte nach `<ziel>.keys-old` gesichert und das neue eingesetzt. Scheitert ein
/// Schritt, kommt alles Erledigte zurück. Fehlertexte nennen nur Dateinamen, nie Inhalte.
pub fn apply_ops(fs: &dyn KeyFs, ops: &[FileOp]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    if let Some(dup) = ops.iter().find(|op| !seen.insert(op.target().to_string_lossy().to_lowercase())) {
        return Err(format!("{} kommt zweimal vor", name(dup.target())));
    }
    // 1. Alle neuen Inhalte neben das Ziel
    let mut written: Vec<PathBuf> = Vec::new();
    for op in ops {
        if let FileOp::Write { path, data, like } = op {
            let neu = with_suffix(path, ".keys-new");
            // Rest eines abgebrochenen Laufs: er gehört uns und würde jedes weitere Schreiben blockieren
            if fs.exists(&neu) {
                let _ = fs.remove(&neu);
            }
            if let Err(e) = fs.write_new(&neu, data, like.as_deref().filter(|_| !fs.exists(path)).unwrap_or(path)) {
                for w in &written {
                    let _ = fs.remove(w);
                }
                return Err(format!("{} nicht geschrieben: {e}", name(path)));
            }
            written.push(neu);
        }
    }
    // 2. Ersetzen, Erledigtes merken
    let mut done = Vec::new();
    let mut failure = None;
    for op in ops {
        let target = op.target();
        let step = (|| -> io::Result<()> {
            if fs.exists(target) {
                fs.replace(target, &with_suffix(target, ".keys-old"))?;
                done.push(Done::Backed(target.to_path_buf()));
            }
            if let FileOp::Write { path, .. } = op {
                fs.replace(&with_suffix(path, ".keys-new"), path)?;
                done.push(Done::Placed(path.to_path_buf()));
            }
            Ok(())
        })();
        if let Err(e) = step {
            failure = Some(format!("{} nicht ersetzt: {e}", name(target)));
            break;
        }
    }
    // 3. Rückfall
    if let Some(err) = failure {
        // Was sich nicht zurückholen ließ, steht in der Meldung: nichts darf still verschwinden
        let mut stuck = Vec::new();
        for d in done.iter().rev() {
            match d {
                Done::Placed(t) => {
                    if fs.remove(t).is_err() {
                        stuck.push(format!("{} ist schon die neue Fassung", name(t)));
                    }
                }
                Done::Backed(t) => {
                    let alt = with_suffix(t, ".keys-old");
                    if fs.replace(&alt, t).is_err() {
                        stuck.push(format!("{} liegt noch als {}", name(t), name(&alt)));
                    }
                }
            }
        }
        for w in &written {
            if fs.exists(w) {
                let _ = fs.remove(w);
            }
        }
        return Err(if stuck.is_empty() { err } else { format!("{err}. Rückfall unvollständig: {}", stuck.join(", ")) });
    }
    // 4. Sicherungen weg; bleibt eine stehen, schadet das nicht
    for d in &done {
        if let Done::Backed(t) = d {
            let _ = fs.remove(&with_suffix(t, ".keys-old"));
        }
    }
    Ok(())
}

/// Dateien unter Windows
pub struct WinFs;

fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Erlaubt die DACL einem der Konten Jeder, Benutzer oder Authentifizierte Benutzer das Lesen?
fn dacl_others_read(path: &Path) -> Option<bool> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, PSECURITY_DESCRIPTOR};
    const OTHERS: [&str; 3] = ["S-1-1-0", "S-1-5-32-545", "S-1-5-11"];
    const READ: u32 = 0x0001 | 0x8000_0000 | 0x1000_0000; // FILE_READ_DATA, GENERIC_READ, GENERIC_ALL
    let name = wide(path);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: name ist nullterminiert, dacl und sd sind Ausgabezeiger auf lokale Variablen.
    let rc = unsafe { GetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), &mut dacl, std::ptr::null_mut(), &mut sd) };
    if rc != 0 {
        return None;
    }
    let mut found = false;
    if !dacl.is_null() {
        // SAFETY: dacl zeigt in den Puffer sd, der bis LocalFree lebt.
        let count = unsafe { (*dacl).AceCount };
        for i in 0..count as u32 {
            let mut ace: *mut c_void = std::ptr::null_mut();
            // SAFETY: i < AceCount, ace ist ein Ausgabezeiger.
            if unsafe { GetAce(dacl, i, &mut ace) } == 0 {
                continue;
            }
            // SAFETY: jede ACE beginnt mit ACE_HEADER; Typ 0 ist ACCESS_ALLOWED_ACE mit SID ab SidStart.
            unsafe {
                if (*(ace as *const ACE_HEADER)).AceType != 0 {
                    continue;
                }
                let allowed = ace as *const ACCESS_ALLOWED_ACE;
                if (*allowed).Mask & READ == 0 {
                    continue;
                }
                let sid = &(*allowed).SidStart as *const u32 as *mut c_void;
                let mut text: *mut u16 = std::ptr::null_mut();
                if ConvertSidToStringSidW(sid, &mut text) != 0 && !text.is_null() {
                    let len = (0..).take_while(|&k| *text.add(k) != 0).count();
                    let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
                    LocalFree(text as *mut c_void);
                    found |= OTHERS.contains(&s.as_str());
                }
            }
        }
    }
    // SAFETY: sd stammt aus GetNamedSecurityInfoW und wird genau einmal freigegeben.
    unsafe { LocalFree(sd as *mut c_void) };
    Some(found)
}

/// Überträgt die Rechte, die `from` selbst trägt, auf `to`; `false`: nichts zu übertragen. Erbt
/// `from` nur vom Ordner, erbt `to` daneben dasselbe, und auf Freigaben ist das Setzen von Rechten
/// oft verboten. Lassen sich die Rechte nicht lesen, ist das ein Fehler: der Schlüssel stünde sonst
/// still mit denen des Ordners da. Ohne `from` und auf Datenträgern ohne Rechte gibt es keine.
fn copy_dacl(from: &Path, to: &Path) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW};
    use windows_sys::Win32::Security::{
        ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorControl, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    use std::ptr::null_mut as no;
    const INHERITED: u8 = 0x10; // INHERITED_ACE
    let (from, to) = (wide(from), wide(to));
    let (mut dacl, mut sd): (*mut ACL, PSECURITY_DESCRIPTOR) = (no(), no());
    // SAFETY: nullterminierte Namen; `dacl` zeigt in `sd`, das bis LocalFree lebt; jede ACE beginnt
    // mit ACE_HEADER.
    unsafe {
        match GetNamedSecurityInfoW(from.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, no(), no(), &mut dacl, no(), &mut sd) {
            0 => {}
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED => return Ok(false),
            rc => return Err(io::Error::from_raw_os_error(rc as i32)),
        }
        let (mut control, mut rev) = (0u16, 0u32);
        let protected = GetSecurityDescriptorControl(sd, &mut control, &mut rev) != 0 && control & SE_DACL_PROTECTED != 0;
        let own = !dacl.is_null()
            && (protected
                || (0..(*dacl).AceCount as u32).any(|i| {
                    let mut ace = no();
                    GetAce(dacl, i, &mut ace) != 0 && (*(ace as *const ACE_HEADER)).AceFlags & INHERITED == 0
                }));
        let mut rc = 0;
        if own {
            let inherit = if protected { PROTECTED_DACL_SECURITY_INFORMATION } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
            rc = SetNamedSecurityInfoW(to.as_ptr() as *mut u16, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | inherit, no(), no(), dacl, no());
        }
        LocalFree(sd);
        if rc == 0 { Ok(own) } else { Err(io::Error::from_raw_os_error(rc as i32)) }
    }
}

/// Alle Pfade in einem Gang in den Papierkorb, ohne Dialoge, in einem eigenen STA-Thread
fn recycle_paths(paths: &[PathBuf]) -> windows::core::Result<()> {
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{FOF_NO_UI, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName};
    use windows::core::PCWSTR;
    // SAFETY: COM im eigenen Thread, wird am Ende wieder freigegeben.
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let result = (|| {
        // SAFETY: Standardaufrufe von IFileOperation, alle Zeichenketten leben bis zum Ende.
        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FOF_NO_UI | FOFX_RECYCLEONDELETE)?;
            for p in paths {
                let name = wide(p);
                let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
                op.DeleteItem(&item, None)?;
            }
            op.PerformOperations()
        }
    })();
    if init.is_ok() {
        // SAFETY: gleicht das erfolgreiche CoInitializeEx dieses Threads aus.
        unsafe { CoUninitialize() };
    }
    result
}

impl KeyFs for WinFs {
    fn list(&self, dir: &Path) -> io::Result<Vec<FileInfo>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            if !e.file_type()?.is_file() {
                continue;
            }
            let meta = e.metadata()?;
            out.push(FileInfo { name: e.file_name().to_string_lossy().into_owned(), modified: meta.modified().ok(), len: meta.len() });
        }
        Ok(out)
    }
    fn read_head(&self, path: &Path, max: usize) -> io::Result<Vec<u8>> {
        use std::io::Read;
        let mut buf = Vec::new();
        std::fs::File::open(path)?.take(max as u64).read_to_end(&mut buf)?;
        Ok(buf)
    }
    fn create_dir(&self, dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)
    }
    fn write_new(&self, path: &Path, data: &[u8], like: &Path) -> io::Result<()> {
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;
        // Rechte vor dem Inhalt, und bis alles steht, kann niemand sonst die Datei öffnen: der
        // Schlüssel ist nie weiter lesbar als vorher
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).share_mode(0).open(path)?;
        let rights = copy_dacl(like, path).map_err(|e| io::Error::new(e.kind(), format!("Zugriffsrechte nicht übertragen: {e}")));
        let done = rights.and_then(|_| f.write_all(data)).and_then(|_| f.sync_all());
        if done.is_err() {
            drop(f);
            let _ = std::fs::remove_file(path);
        }
        done
    }
    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
        let (f, t) = (wide(from), wide(to));
        // SAFETY: beide Zeichenketten sind nullterminiert und leben bis nach dem Aufruf.
        if unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    fn remove(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
    fn others_can_read(&self, path: &Path) -> Option<bool> {
        dacl_others_read(path)
    }
    fn has_recycle_bin(&self, path: &Path) -> bool {
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        let s = path.to_string_lossy();
        let b = s.as_bytes();
        // UNC-Pfade (Freigaben) haben keinen Papierkorb; sonst nur feste Laufwerke (DRIVE_FIXED = 3)
        if b.len() < 2 || b[1] != b':' {
            return false;
        }
        let root: Vec<u16> = format!("{}:\\", &s[..1]).encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { GetDriveTypeW(root.as_ptr()) == 3 }
    }
    fn recycle(&self, paths: &[PathBuf]) -> Result<(), Vec<PathBuf>> {
        let list = paths.to_vec();
        let _ = std::thread::spawn(move || recycle_paths(&list)).join();
        let left: Vec<PathBuf> = paths.iter().filter(|p| p.exists()).cloned().collect();
        if left.is_empty() { Ok(()) } else { Err(left) }
    }
}

#[cfg(test)]
pub(crate) mod mem {
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;

    use super::*;

    /// Dateien im Speicher; Schlüssel ist der Pfad in Kleinbuchstaben, wie Windows ihn vergleicht
    #[derive(Default)]
    pub(crate) struct MemFs {
        pub files: Mutex<HashMap<String, (PathBuf, Vec<u8>, SystemTime)>>,
        pub dirs: Mutex<HashSet<String>>,
        /// Das n-te `replace` (ab 0 gezählt) scheitert
        pub fail_replace_after: Option<usize>,
        /// Nach dem ersten Fehler scheitert auch jedes weitere `replace` (Rückfall)
        pub fail_rollback: bool,
        pub replaces: Mutex<usize>,
        pub others: HashSet<PathBuf>,
        pub reads: Mutex<Vec<(PathBuf, usize)>>,
        pub recycled: Mutex<Vec<PathBuf>>,
        /// Ordner, deren `list` mit einem Fehler (nicht NotFound) scheitert, etwa Freigabe ohne Verbindung
        pub fail_list: Vec<PathBuf>,
        /// Ordner, deren `list` so lange braucht (tote Freigabe)
        pub slow_list: Vec<(PathBuf, std::time::Duration)>,
        /// Ordner ohne Papierkorb (Freigabe, USB-Stick)
        pub no_recycle: Vec<PathBuf>,
    }

    fn key(p: &Path) -> String {
        // `\\srv\keys\a`.parent() endet auf `\`, der Ordner selbst nicht
        p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
    }

    impl MemFs {
        pub(crate) fn with_dir(dir: &Path) -> Self {
            let fs = MemFs::default();
            fs.dirs.lock().unwrap().insert(key(dir));
            fs
        }
        pub(crate) fn add_dir(&self, dir: &Path) {
            self.dirs.lock().unwrap().insert(key(dir));
        }
        pub(crate) fn put(&self, path: &Path, data: &[u8], modified: SystemTime) {
            self.files.lock().unwrap().insert(key(path), (path.to_path_buf(), data.to_vec(), modified));
        }
        pub(crate) fn get(&self, path: &Path) -> Option<Vec<u8>> {
            self.files.lock().unwrap().get(&key(path)).map(|f| f.1.clone())
        }
        pub(crate) fn names(&self) -> Vec<String> {
            let mut v: Vec<String> = self.files.lock().unwrap().values().map(|f| f.0.file_name().unwrap().to_string_lossy().into_owned()).collect();
            v.sort();
            v
        }
    }

    impl KeyFs for MemFs {
        fn list(&self, dir: &Path) -> io::Result<Vec<FileInfo>> {
            if let Some((_, wait)) = self.slow_list.iter().find(|(d, _)| key(d) == key(dir)) {
                std::thread::sleep(*wait);
            }
            if self.fail_list.iter().any(|d| key(d) == key(dir)) {
                return Err(io::Error::other("Netzwerkpfad nicht gefunden"));
            }
            if !self.dirs.lock().unwrap().contains(&key(dir)) {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(self
                .files
                .lock()
                .unwrap()
                .values()
                .filter(|f| f.0.parent().map(key) == Some(key(dir)))
                .map(|f| FileInfo { name: f.0.file_name().unwrap().to_string_lossy().into_owned(), modified: Some(f.2), len: f.1.len() as u64 })
                .collect())
        }
        fn has_recycle_bin(&self, path: &Path) -> bool {
            !self.no_recycle.iter().any(|d| key(path).starts_with(&key(d)))
        }
        fn read_head(&self, path: &Path, max: usize) -> io::Result<Vec<u8>> {
            self.reads.lock().unwrap().push((path.to_path_buf(), max));
            let files = self.files.lock().unwrap();
            let f = files.get(&key(path)).ok_or(io::ErrorKind::NotFound)?;
            Ok(f.1[..f.1.len().min(max)].to_vec())
        }
        fn create_dir(&self, dir: &Path) -> io::Result<()> {
            self.dirs.lock().unwrap().insert(key(dir));
            Ok(())
        }
        fn write_new(&self, path: &Path, data: &[u8], _like: &Path) -> io::Result<()> {
            let mut files = self.files.lock().unwrap();
            if files.contains_key(&key(path)) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            files.insert(key(path), (path.to_path_buf(), data.to_vec(), SystemTime::now()));
            Ok(())
        }
        fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
            let mut n = self.replaces.lock().unwrap();
            if Some(*n) == self.fail_replace_after || (self.fail_rollback && self.fail_replace_after.is_some_and(|f| *n > f)) {
                *n += 1;
                return Err(io::Error::other("Ersetzen gescheitert (Test)"));
            }
            *n += 1;
            let mut files = self.files.lock().unwrap();
            let (_, data, time) = files.remove(&key(from)).ok_or(io::ErrorKind::NotFound)?;
            files.insert(key(to), (to.to_path_buf(), data, time));
            Ok(())
        }
        fn remove(&self, path: &Path) -> io::Result<()> {
            self.files.lock().unwrap().remove(&key(path)).map(|_| ()).ok_or(io::ErrorKind::NotFound.into())
        }
        fn exists(&self, path: &Path) -> bool {
            self.files.lock().unwrap().contains_key(&key(path))
        }
        fn others_can_read(&self, path: &Path) -> Option<bool> {
            Some(self.others.contains(path))
        }
        fn recycle(&self, paths: &[PathBuf]) -> Result<(), Vec<PathBuf>> {
            for p in paths {
                self.files.lock().unwrap().remove(&key(p));
                self.recycled.lock().unwrap().push(p.clone());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mem::MemFs;
    use super::*;

    fn dir() -> PathBuf {
        PathBuf::from(r"C:\Users\t\.ssh")
    }

    fn write(name: &str, data: &str) -> FileOp {
        FileOp::Write { path: dir().join(name), data: Zeroizing::new(data.as_bytes().to_vec()), like: None }
    }

    fn sample() -> MemFs {
        let fs = MemFs::with_dir(&dir());
        fs.put(&dir().join("id_a"), b"alt-a", SystemTime::UNIX_EPOCH);
        fs.put(&dir().join("id_a.pub"), b"alt-a-pub", SystemTime::UNIX_EPOCH);
        fs
    }

    /// Eine Datei nur für den eigenen Benutzer bleibt es auch nach dem Ersetzen.
    #[test]
    fn replacing_keeps_access_rights() {
        let dir = std::env::temp_dir().join(format!("rdpm-dacl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let icacls = |p: &Path, args: &[&str]| {
            let out = std::process::Command::new("icacls").arg(p).args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        // Der Ordner lässt alle lesen, die Datei nicht
        icacls(&dir, &["/grant", "*S-1-1-0:(OI)(CI)(R)"]);
        let (key, plain) = (dir.join("id_x"), dir.join("id_y"));
        for p in [&key, &plain] {
            std::fs::write(p, b"alt").unwrap();
        }
        icacls(&key, &["/inheritance:r", "/grant", &format!("{}:F", std::env::var("USERNAME").unwrap())]);
        assert_eq!((WinFs.others_can_read(&key), WinFs.others_can_read(&plain)), (Some(false), Some(true)));
        // Nur eigene Rechte werden gesetzt; geerbte kommen vom Ordner (auf Freigaben oft nicht setzbar)
        let probe = dir.join("probe");
        std::fs::write(&probe, b"").unwrap();
        assert!(!copy_dacl(&plain, &probe).unwrap(), "nur geerbt");
        assert!(!copy_dacl(&dir.join("fehlt"), &probe).unwrap());
        assert!(copy_dacl(&key, &probe).unwrap(), "eigene Rechte");
        assert!(copy_dacl(&dir.join("a<b"), &probe).is_err(), "nicht lesbar ist nicht 'keine Rechte'");
        let ops = [&key, &plain].map(|p| FileOp::Write { path: p.clone(), data: Zeroizing::new(b"neu".to_vec()), like: None });
        apply_ops(&WinFs, &ops).unwrap();
        assert_eq!(std::fs::read(&key).unwrap(), b"neu");
        assert_eq!((WinFs.others_can_read(&key), WinFs.others_can_read(&plain)), (Some(false), Some(true)));
        // Umbenannt oder eine neue Datei daneben: Rechte des Schlüssels, nicht die des Ordners
        let moved = dir.join("id_z");
        let ops = [FileOp::Write { path: moved.clone(), data: Zeroizing::new(b"neu".to_vec()), like: Some(key.clone()) }, FileOp::Remove(key.clone())];
        apply_ops(&WinFs, &ops).unwrap();
        assert_eq!((WinFs.exists(&key), WinFs.others_can_read(&moved)), (false, Some(false)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ops_write_and_remove_together() {
        let fs = sample();
        apply_ops(&fs, &[write("id_b", "neu-b"), write("id_a.pub", "neu-pub"), FileOp::Remove(dir().join("id_a"))]).unwrap();
        assert_eq!(fs.names(), ["id_a.pub", "id_b"]);
        assert_eq!(fs.get(&dir().join("id_a.pub")).unwrap(), b"neu-pub");
        assert_eq!(fs.get(&dir().join("id_b")).unwrap(), b"neu-b");
    }

    #[test]
    fn failed_replace_restores_everything() {
        // id_a und id_a.pub: sichern und ersetzen (je 2), id_b neu (1) = 5 Ersetzungen
        for fail in 0..5 {
            let mut fs = sample();
            fs.fail_replace_after = Some(fail);
            let err = apply_ops(&fs, &[write("id_a", "neu-a"), write("id_a.pub", "neu-pub"), write("id_b", "neu-b")]).unwrap_err();
            assert_eq!(fs.names(), ["id_a", "id_a.pub"], "Fehler bei Ersetzen {fail}");
            assert_eq!(fs.get(&dir().join("id_a")).unwrap(), b"alt-a");
            assert_eq!(fs.get(&dir().join("id_a.pub")).unwrap(), b"alt-a-pub");
            assert!(err.contains("nicht ersetzt") && err.contains("id_"), "{err}");
        }
    }

    #[test]
    fn stale_neu_file_is_replaced() {
        let fs = sample();
        fs.put(&dir().join("id_a.keys-new"), b"rest", SystemTime::UNIX_EPOCH);
        apply_ops(&fs, &[write("id_a", "neu-a")]).unwrap();
        assert_eq!(fs.get(&dir().join("id_a")).unwrap(), b"neu-a");
        assert_eq!(fs.names(), ["id_a", "id_a.pub"]);
    }

    #[test]
    fn failed_rollback_names_hidden_file() {
        let mut fs = sample();
        fs.fail_replace_after = Some(1);
        fs.fail_rollback = true;
        let err = apply_ops(&fs, &[write("id_a", "neu-a")]).unwrap_err();
        assert!(err.contains("id_a.keys-old"), "{err}");
    }

    #[test]
    fn same_target_twice_is_refused_before_anything() {
        let fs = sample();
        assert!(apply_ops(&fs, &[write("id_a", "x"), FileOp::Remove(dir().join("ID_A"))]).is_err());
        assert_eq!(fs.get(&dir().join("id_a")).unwrap(), b"alt-a");
        assert_eq!(*fs.replaces.lock().unwrap(), 0);
    }

    #[test]
    fn error_text_never_contains_data() {
        let mut fs = sample();
        fs.fail_replace_after = Some(0);
        let err = apply_ops(&fs, &[write("id_a", "GEHEIMER-INHALT")]).unwrap_err();
        assert!(!err.contains("GEHEIMER"), "{err}");
    }

    #[test]
    fn exists_ignores_case() {
        let fs = sample();
        assert!(fs.exists(&dir().join("ID_A")));
        let tmp = std::env::temp_dir().join(format!("ssh-exists-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("id_x"), b"x").unwrap();
        assert!(WinFs.exists(&tmp.join("ID_X")));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn winfs_knows_where_a_recycle_bin_is() {
        let fs = WinFs;
        assert!(fs.has_recycle_bin(Path::new(r"C:\Schluessel\id_a")), "festes Laufwerk");
        assert!(!fs.has_recycle_bin(Path::new(r"\\srv\keys\id_a")), "Freigabe");
    }

    #[test]
    fn winfs_round_trip_in_temp_dir() {
        let tmp = std::env::temp_dir().join(format!("ssh-files-{}-{}", std::process::id(), SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()));
        WinFs.create_dir(&tmp).unwrap();
        let op = |name: &str, data: &str| FileOp::Write { path: tmp.join(name), data: Zeroizing::new(data.as_bytes().to_vec()), like: None };
        apply_ops(&WinFs, &[op("id_t", "eins"), op("id_t.pub", "pub")]).unwrap();
        apply_ops(&WinFs, &[op("id_t", "zwei"), FileOp::Remove(tmp.join("id_t.pub"))]).unwrap();
        let mut names: Vec<String> = WinFs.list(&tmp).unwrap().into_iter().map(|f| f.name).collect();
        names.sort();
        assert_eq!(names, ["id_t"]);
        assert_eq!(WinFs.read_head(&tmp.join("id_t"), 3).unwrap(), b"zwe");
        assert!(WinFs.others_can_read(&tmp.join("id_t")).is_some());
        assert_eq!(WinFs.list(&tmp.join("fehlt")).unwrap_err().kind(), io::ErrorKind::NotFound);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
