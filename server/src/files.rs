//! Dateien im Datenordner so ersetzen, dass ein Absturz oder Stromausfall höchstens den vorigen
//! Stand übrig lässt, und die Revision immer zum Inhalt der Datenbank passt.
//!
//! Datenbank (`<name>.rdpdb`) und Revision (`<name>.rev`) sind zwei Dateien. Vor dem Tausch der
//! Datenbank liegt die neue Revision deshalb schon als `<name>.<SHA-256 der neuen Datenbank>.rev-neu`
//! daneben. Bricht es dazwischen ab, entscheidet `recover` beim nächsten Start am Inhalt, ob der
//! Tausch noch stattgefunden hat.

use std::collections::BTreeMap;
use std::io::{Result, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PENDING: &str = ".rev-neu";

pub fn db_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.rdpdb"))
}

pub fn rev_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.rev"))
}

/// Je Konto-ID der Zeitpunkt der letzten Anmeldung (Unix-Sekunden, JSON). Steht neben der Datenbank,
/// weil sonst jede Anmeldung eine neue Fassung wäre, die alle PCs holen.
fn logins_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.logins.json"))
}

/// Fehlt die Datei oder ist sie beschädigt, beginnt die Aufzeichnung von vorn.
pub fn logins(dir: &Path, name: &str) -> BTreeMap<String, u64> {
    std::fs::read(logins_path(dir, name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save_logins(dir: &Path, name: &str, logins: &BTreeMap<String, u64>) -> Result<()> {
    let tmp = dir.join(format!("{name}.logins-tmp"));
    std::fs::write(&tmp, serde_json::to_vec(logins)?).and_then(|_| replace(&tmp, &logins_path(dir, name))).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// So viele frühere Revisionen merkt sich der Server je Datenbank.
const PAST_REVISIONS: usize = 500;

fn past_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.revs"))
}

/// Frühere Revisionen, eine je Zeile, neueste zuletzt. Fehlt die Datei, beginnt die Liste von vorn.
pub fn past_revisions(dir: &Path, name: &str) -> Vec<String> {
    std::fs::read_to_string(past_path(dir, name)).map(|s| s.lines().map(String::from).collect()).unwrap_or_default()
}

pub fn save_past_revisions(dir: &Path, name: &str, past: &[String]) -> Result<()> {
    let tmp = dir.join(format!("{name}.revs-tmp"));
    let text = past[past.len().saturating_sub(PAST_REVISIONS)..].join("\n");
    std::fs::write(&tmp, text).and_then(|_| replace(&tmp, &past_path(dir, name))).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Gibt es eine Datenbank unter diesem Namen?
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Found {
    No,
    Yes,
    /// Nur in anderer Groß- und Kleinschreibung
    OtherCase,
}

/// Sucht `name` genau so, wie die Datei im Ordner heißt. Windows öffnet sie unter jeder Schreibweise:
/// jede hätte sonst ihre eigene Sperre und ihre eigenen OTP-Versuche.
pub fn find(dir: &Path, name: &str) -> Found {
    let want = format!("{name}.rdpdb");
    let mut found = Found::No;
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        match f.file_name().to_str() {
            Some(n) if n == want => return Found::Yes,
            Some(n) if n.eq_ignore_ascii_case(&want) => found = Found::OtherCase,
            _ => {}
        }
    }
    found
}

/// Inhalt einer geschriebenen Datei auf den Datenträger bringen.
pub fn sync_file(p: &Path) -> Result<()> {
    std::fs::OpenOptions::new().write(true).open(p)?.sync_all()
}

/// Umbenennungen im Ordner auf den Datenträger bringen. Unter Windows geht das nicht je Ordner,
/// dort hält das Journal von NTFS die Reihenfolge ein.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn write_synced(p: &Path, data: &[u8]) -> Result<()> {
    let mut f = std::fs::File::create(p)?;
    f.write_all(data)?;
    f.sync_all()
}

/// Ersetzt `to` durch `from`. Unter Windows hält ein Virenscanner oder eine Sicherung die Datei
/// manchmal kurz offen (Zugriff verweigert oder Fehler 32): dann noch ein paar Mal versuchen.
fn replace(from: &Path, to: &Path) -> Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if (e.kind() == std::io::ErrorKind::PermissionDenied || cfg!(windows) && e.raw_os_error() == Some(32)) && tries < 5 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            r => return r,
        }
    }
}

fn digest(p: &Path) -> Result<String> {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut std::fs::File::open(p)?, &mut h)?;
    Ok(crate::hex(&h.finalize()))
}

/// Setzt nur die Revision (der Inhalt der Datenbank bleibt).
pub fn set_revision(dir: &Path, name: &str, revision: &str) -> Result<()> {
    let tmp = dir.join(format!("{name}.rev-tmp"));
    write_synced(&tmp, revision.as_bytes()).and_then(|_| replace(&tmp, &rev_path(dir, name))).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    sync_dir(dir);
    Ok(())
}

/// Ersetzt die Datenbank `name` durch `tmp` (im selben Ordner) und setzt ihre Revision.
pub fn swap(dir: &Path, name: &str, tmp: &Path, revision: &str) -> Result<()> {
    sync_file(tmp)?;
    let pending = dir.join(format!("{name}.{}{PENDING}", digest(tmp)?));
    write_synced(&pending, revision.as_bytes())
        .and_then(|_| {
            sync_dir(dir);
            replace(tmp, &db_path(dir, name))
        })
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&pending);
        })?;
    sync_dir(dir);
    // Ab hier gilt der neue Inhalt. Geht das Umbenennen nicht, die Revision direkt schreiben; geht
    // auch das nicht, bleibt `pending` liegen und der nächste Start holt es nach.
    if replace(&pending, &rev_path(dir, name)).is_err() {
        std::fs::write(rev_path(dir, name), revision)?;
        let _ = std::fs::remove_file(&pending);
    }
    sync_dir(dir);
    Ok(())
}

/// Beim Start: unterbrochene Vorgänge abschließen. Hat die Datenbank schon den neuen Inhalt, gilt
/// auch dessen Revision, sonst war der Tausch nicht mehr dran und die alte bleibt.
pub fn recover(dir: &Path) -> std::result::Result<(), String> {
    let list = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for p in list.flatten().map(|f| f.path()) {
        let file = p.file_name().and_then(|f| f.to_str()).unwrap_or("");
        let Some((name, want)) = file.strip_suffix(PENDING).and_then(|s| s.split_once('.')) else { continue };
        let db = db_path(dir, name);
        let done = if db.exists() && digest(&db).map_err(|e| format!("{}: {e}", db.display()))? == want {
            replace(&p, &rev_path(dir, name))
        } else {
            std::fs::remove_file(&p)
        };
        done.map_err(|e| format!("{}: {e}", p.display()))?;
    }
    sync_dir(dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rdpm-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn state(d: &Path) -> (String, String, usize) {
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        (read(db_path(d, "team")), read(rev_path(d, "team")), std::fs::read_dir(d).unwrap().count())
    }

    #[test]
    fn swap_leaves_only_db_and_revision() {
        let d = dir("swap");
        for (text, rev) in [("eins", "r1"), ("zwei", "r2")] {
            let tmp = d.join("team.upload");
            std::fs::write(&tmp, text).unwrap();
            swap(&d, "team", &tmp, rev).unwrap();
            assert_eq!(state(&d), (text.to_string(), rev.to_string(), 2));
        }
        set_revision(&d, "team", "r3").unwrap();
        assert_eq!(state(&d), ("zwei".to_string(), "r3".to_string(), 2));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Absturz vor und nach dem Tausch der Datenbank: Revision und Inhalt passen danach zusammen.
    #[test]
    fn recover_matches_revision_to_content() {
        let d = dir("recover");
        let new = d.join("neu");
        std::fs::write(&new, "neu").unwrap();
        let pending = d.join(format!("team.{}{PENDING}", digest(&new).unwrap()));
        std::fs::remove_file(&new).unwrap();
        for (content, rev) in [("alt", "r1"), ("neu", "r2")] {
            std::fs::write(db_path(&d, "team"), content).unwrap();
            std::fs::write(rev_path(&d, "team"), "r1").unwrap();
            std::fs::write(&pending, "r2").unwrap();
            recover(&d).unwrap();
            assert_eq!(state(&d), (content.to_string(), rev.to_string(), 2));
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
