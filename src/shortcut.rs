//! Desktopverknüpfung einer Verbindung: startet `Remoteject.exe <id>`. Läuft das Programm schon,
//! verbindet die laufende Instanz (`jumplist::forward_to_running`). In der Verknüpfung steht nur die
//! ID, keine Zugangsdaten.

use std::path::{Path, PathBuf};
use windows::core::{Interface, HSTRING};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ};
use windows::Win32::UI::Shell::{FOLDERID_Desktop, IShellLinkW, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT};

fn new_link() -> Result<IShellLinkW, String> {
    unsafe {
        // STA; schon initialisiert ist auch recht
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())
    }
}

/// Parameter einer vorhandenen Verknüpfung, `None`, wenn sie sich nicht lesen lässt.
fn arguments(path: &Path) -> Option<String> {
    let link = new_link().ok()?;
    let mut buf = [0u16; 1024];
    unsafe {
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(path.as_os_str()), STGM_READ).ok()?;
        link.GetArguments(&mut buf).ok()?;
    }
    Some(String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0)?]))
}

/// Platz für die Verknüpfung: nach dem Namen der Verbindung. Liegt dort schon eine fremde Datei
/// (gleicher Name in einem anderen Ordner des Baums), mit Nummer; die eigene wird ersetzt.
fn free_path(dir: &Path, name: &str, id: &str) -> PathBuf {
    let base = crate::jumplist::safe_file_name(name, "Remoteject");
    let mut n = 1;
    loop {
        let file = if n == 1 { format!("{base}.lnk") } else { format!("{base} ({n}).lnk") };
        let path = dir.join(file);
        if !path.exists() || arguments(&path).is_some_and(|a| crate::model::same_id(&a, id)) {
            return path;
        }
        n += 1;
    }
}

/// Verknüpfung in `dir` anlegen.
fn create(dir: &Path, exe: &Path, name: &str, id: &str) -> Result<PathBuf, String> {
    let path = free_path(dir, name, id);
    let link = new_link()?;
    let exe_s = HSTRING::from(exe.as_os_str());
    let save = || -> windows::core::Result<()> {
        unsafe {
            link.SetPath(&exe_s)?;
            link.SetArguments(&HSTRING::from(id))?;
            if let Some(d) = exe.parent() {
                link.SetWorkingDirectory(&HSTRING::from(d.as_os_str()))?;
            }
            link.SetIconLocation(&exe_s, 0)?;
            link.SetDescription(&HSTRING::from(format!("Remoteject: {name}")))?;
            link.cast::<IPersistFile>()?.Save(&HSTRING::from(path.as_os_str()), true)
        }
    };
    save().map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// Verknüpfung auf dem Desktop des angemeldeten Benutzers (auch umgeleitet, etwa nach OneDrive).
pub fn on_desktop(name: &str, id: &str) -> Result<PathBuf, String> {
    let desktop = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).map_err(|e| e.to_string())?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as _));
        PathBuf::from(s.map_err(|e| e.to_string())?)
    };
    create(&desktop, &std::env::current_exe().map_err(|e| e.to_string())?, name, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nochmal anlegen ersetzt die eigene Verknüpfung; eine andere Verbindung gleichen Namens und
    /// eine fremde Datei bleiben stehen.
    #[test]
    fn own_link_is_replaced_others_stay() {
        let dir = std::env::temp_dir().join(format!("rdpm-lnk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = std::env::current_exe().unwrap();
        let (a, b) = ("11111111-2222-3333-4444-555555555555", "AAAAAAAA-2222-3333-4444-555555555555");
        let first = create(&dir, &exe, "DC-01: neu", a).unwrap();
        assert_eq!(first, dir.join("DC-01_ neu.lnk"));
        assert_eq!(arguments(&first).as_deref(), Some(a));
        assert_eq!(create(&dir, &exe, "DC-01: neu", b).unwrap(), dir.join("DC-01_ neu (2).lnk"));
        assert_eq!(create(&dir, &exe, "DC-01: neu", a).unwrap(), first);
        assert_eq!(create(&dir, &exe, "DC-01: neu", &b.to_lowercase()).unwrap(), dir.join("DC-01_ neu (2).lnk"));
        std::fs::write(dir.join("Datev.lnk"), b"keine Verkn\xc3\xbcpfung").unwrap();
        assert_eq!(create(&dir, &exe, "Datev", a).unwrap(), dir.join("Datev (2).lnk"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
