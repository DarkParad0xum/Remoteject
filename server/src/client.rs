//! Programmdateien für die Updates: `update.json` (vom Herausgeber signiert, geprüft wird im Programm), die exe
//! und die system.msi liegen zusammen in einem Ordner. make-release.ps1 füllt ihn.

use std::path::{Path, PathBuf};

use crate::i18n::{t, tf};

pub const EXE: &str = "Remoteject.exe";
pub const MSI: &str = "Remoteject-system.msi";

/// Inhalt von `update.json`, nur wenn beide Dateien mit der Größe daraus danebenliegen.
pub fn manifest(dir: &Path) -> Option<serde_json::Value> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("update.json")).ok()?).ok()?;
    let fits = |file: &str, size: &str| std::fs::metadata(dir.join(file)).is_ok_and(|m| m.is_file() && Some(m.len()) == v[size].as_u64());
    (fits(EXE, "size") && fits(MSI, "msi_size")).then_some(v)
}

/// Pfad einer der beiden Dateien, für jeden anderen Namen `None`.
pub fn path_of(dir: &Path, name: &str) -> Option<PathBuf> {
    [EXE, MSI].contains(&name).then(|| dir.join(name)).filter(|p| p.is_file())
}

/// Zeile für das Log beim Start.
pub fn note(dir: Option<&Path>) -> String {
    match dir.and_then(manifest) {
        Some(v) => tf("Updates für Remoteject: Version {}", "Updates for Remoteject: version {}", &[v["version"].as_str().unwrap_or("?")]),
        None => t("Updates für Remoteject: keine Programmdateien beigelegt", "Updates for Remoteject: no program files included").into(),
    }
}
