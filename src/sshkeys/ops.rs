//! Aktionen als Liste von Dateischritten planen: Neu, Bearbeiten, PuTTY speichern, Löschen. Geschrieben
//! wird erst mit `files::apply_ops`. Dazu PuTTYgen finden und öffnen.

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use ssh_key::PrivateKey;

use super::files::{FileOp, KeyFs};
use super::keys::{KeyKind, KeyRow};
use super::openssh::{self, KeyType, OpenError};
use super::ppk;

/// Neuer Schlüssel
pub struct NewKey {
    pub name: String,
    pub kind: KeyType,
    pub comment: String,
    pub pass: Option<Zeroizing<String>>,
}

pub enum PassChange {
    Keep,
    Remove,
    Set(Zeroizing<String>),
}

/// Bearbeiten in einem Gang
pub struct Edit {
    pub new_name: String,
    pub comment: String,
    pub old_pass: Option<Zeroizing<String>>,
    pub pass: PassChange,
}

#[derive(Debug, PartialEq, Eq)]
pub enum EditError {
    NeedPassphrase,
    WrongPassphrase,
    NameTaken,
    BadName(&'static str),
    Other(String),
}

/// Dateiname für einen Schlüssel: nicht leer, keine Zeichen, die Windows verbietet, keine Namen
/// der OpenSSH-Dateien und keine Endung, die das Lesen anders deuten würde.
pub fn valid_name(name: &str) -> Result<(), &'static str> {
    let lower = name.to_lowercase();
    if name.trim().is_empty() {
        return Err("Name fehlt");
    }
    if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || name.chars().any(char::is_control) {
        return Err("Name enthält ein Zeichen, das Windows nicht erlaubt");
    }
    if ["config", "known_hosts", "authorized_keys", "authorized_keys2", "environment"].contains(&lower.as_str()) {
        return Err("Name gehört einer OpenSSH-Datei");
    }
    if [".pub", ".ppk", ".old", ".bak", ".tmp", ".keys-new", ".keys-old"].iter().any(|e| lower.ends_with(e)) {
        return Err("Name darf nicht auf .pub, .ppk, .old, .bak oder .tmp enden");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err("Name darf nicht mit Punkt oder Leerzeichen enden");
    }
    Ok(())
}

fn with_ext(path: &Path, ext: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(ext);
    PathBuf::from(s)
}

/// `like`: Vorlage für die Zugriffsrechte, falls es `path` noch nicht gibt
fn write(path: PathBuf, data: impl Into<Vec<u8>>, like: Option<&Path>) -> FileOp {
    FileOp::Write { path, data: Zeroizing::new(data.into()), like: like.map(Path::to_path_buf) }
}

fn salt() -> [u8; 16] {
    let mut s = [0u8; 16];
    rand_core_010::Rng::fill_bytes(&mut super::rng(), &mut s);
    s
}

/// Neuer Schlüssel: privat und `.pub`. Fehlt der Ordner, wird er hier angelegt.
pub fn create_ops(fs: &dyn KeyFs, dir: &Path, req: &NewKey) -> Result<Vec<FileOp>, String> {
    valid_name(&req.name).map_err(str::to_string)?;
    let private = dir.join(&req.name);
    if [private.clone(), with_ext(&private, ".pub"), with_ext(&private, ".ppk")].iter().any(|p| fs.exists(p)) {
        return Err("Name schon vergeben".into());
    }
    if fs.list(dir).is_err() {
        fs.create_dir(dir).map_err(|e| format!("Ordner {} nicht angelegt: {e}", dir.display()))?;
    }
    let key = openssh::generate(req.kind, &req.comment)?;
    let (text, public) = openssh::encode(&key, req.pass.as_deref().map(|p| p.as_str()))?;
    Ok(vec![write(with_ext(&private, ".pub"), public, None), write(private, text.as_bytes(), None)])
}

/// Privaten Schlüssel der Zeile öffnen, entschlüsselt
fn open_row(fs: &dyn KeyFs, row: &KeyRow, pass: Option<&str>) -> Result<PrivateKey, EditError> {
    let path = row.private.as_ref().filter(|_| row.kind == KeyKind::Pair).ok_or(EditError::Other("Kein privater Schlüssel".into()))?;
    let bytes = Zeroizing::new(fs.read_head(path, 64 * 1024).map_err(|e| EditError::Other(format!("{} nicht lesbar: {e}", row.name)))?);
    let text = Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned());
    openssh::open(&text, pass).map_err(|e| match e {
        OpenError::NeedPassphrase => EditError::NeedPassphrase,
        OpenError::WrongPassphrase => EditError::WrongPassphrase,
        OpenError::Unsupported(s) => EditError::Other(s),
    })
}

/// Name, Kommentar und Passwort in einem Gang. Eine vorhandene `.ppk` wird mit dem neuen Passwort
/// neu geschrieben und beim Umbenennen mit umbenannt. Ein neuer Name, der sich nur in der
/// Schreibweise unterscheidet, bleibt dieselbe Datei.
pub fn edit_ops(fs: &dyn KeyFs, row: &KeyRow, edit: &Edit) -> Result<Vec<FileOp>, EditError> {
    let old_pass = edit.old_pass.as_deref().map(|p| p.as_str());
    let mut key = open_row(fs, row, old_pass)?;
    valid_name(&edit.new_name).map_err(EditError::BadName)?;
    let old_private = row.private.clone().ok_or(EditError::Other("Kein privater Schlüssel".into()))?;
    let renamed = edit.new_name.to_lowercase() != row.name.to_lowercase();
    let private = if renamed { old_private.with_file_name(&edit.new_name) } else { old_private.clone() };
    if renamed && [private.clone(), with_ext(&private, ".pub"), with_ext(&private, ".ppk")].iter().any(|p| fs.exists(p)) {
        return Err(EditError::NameTaken);
    }
    key.set_comment(edit.comment.as_str());
    let new_pass: Option<&str> = match &edit.pass {
        PassChange::Keep => if row.encrypted == Some(true) { old_pass } else { None },
        PassChange::Remove => None,
        PassChange::Set(p) => Some(p.as_str()),
    };
    let (text, public) = openssh::encode(&key, new_pass).map_err(EditError::Other)?;
    let public_path = if renamed { with_ext(&private, ".pub") } else { row.public.clone().unwrap_or_else(|| with_ext(&private, ".pub")) };
    let mut ops = vec![write(private.clone(), text.as_bytes(), Some(&old_private)), write(public_path, public, row.public.as_deref())];
    if row.ppk.is_some() {
        let ppk_text = ppk::write_ppk(&key, new_pass, salt(), "\n").map_err(EditError::Other)?;
        let ppk_path = if renamed { with_ext(&private, ".ppk") } else { row.ppk.clone().unwrap_or_else(|| with_ext(&private, ".ppk")) };
        ops.push(write(ppk_path, ppk_text.as_bytes(), Some(&old_private)));
    }
    if renamed {
        ops.push(FileOp::Remove(old_private));
        ops.extend(row.public.iter().chain(row.ppk.iter()).cloned().map(FileOp::Remove));
    }
    Ok(ops)
}

/// `<name>.ppk` mit dem Passwort des Schlüssels (keines, wenn er keines hat)
pub fn ppk_ops(fs: &dyn KeyFs, row: &KeyRow, pass: Option<&str>) -> Result<Vec<FileOp>, EditError> {
    let key = open_row(fs, row, pass)?;
    let keep = if row.encrypted == Some(true) { pass } else { None };
    let text = ppk::write_ppk(&key, keep, salt(), "\n").map_err(EditError::Other)?;
    let private = row.private.clone().ok_or(EditError::Other("Kein privater Schlüssel".into()))?;
    Ok(vec![write(row.ppk.clone().unwrap_or_else(|| with_ext(&private, ".ppk")), text.as_bytes(), Some(&private))])
}

/// Alle Dateien eines Schlüssels, für den Papierkorb
pub fn delete_paths(row: &KeyRow) -> Vec<PathBuf> {
    row.private.iter().chain(row.public.iter()).chain(row.ppk.iter()).cloned().collect()
}

/// PuTTYgen: erst die Installation, dann neben `Remoteject.exe`
pub fn find_puttygen(exe_dir: &Path, program_files: Option<&Path>, exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    program_files.map(|pf| pf.join("PuTTY").join("PUTTYGEN.EXE")).into_iter().chain(std::iter::once(exe_dir.join("puttygen.exe"))).find(|p| exists(p))
}

/// Öffnet den Schlüssel in PuTTYgen; das Fenster geht auf, Remoteject wartet nicht
pub fn open_in_puttygen(exe: &Path, key: &Path) -> Result<(), String> {
    std::process::Command::new(exe).arg(key).spawn().map(|_| ()).map_err(|e| format!("PuTTYgen nicht gestartet: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sshkeys::files::apply_ops;
    use crate::sshkeys::files::mem::MemFs;
    use crate::sshkeys::keys::{self, Scan};
    use std::time::SystemTime;

    fn home() -> PathBuf {
        PathBuf::from(r"C:\Users\t")
    }
    fn ssh() -> PathBuf {
        home().join(".ssh")
    }
    fn scan(fs: &MemFs) -> Scan {
        keys::scan(fs, &ssh(), &home(), "t")
    }
    fn row(fs: &MemFs, name: &str) -> KeyRow {
        scan(fs).rows.into_iter().find(|r| r.name == name).unwrap()
    }
    fn new_key(name: &str, pass: Option<&str>) -> NewKey {
        NewKey { name: name.into(), kind: KeyType::Ed25519, comment: "neu".into(), pass: pass.map(|p| Zeroizing::new(p.to_string())) }
    }
    fn text(fs: &MemFs, name: &str) -> String {
        String::from_utf8(fs.get(&ssh().join(name)).unwrap()).unwrap()
    }
    fn pw(p: &str) -> Option<Zeroizing<String>> {
        Some(Zeroizing::new(p.to_string()))
    }

    #[test]
    fn create_writes_pair_and_creates_dir() {
        let fs = MemFs::default();
        let ops = create_ops(&fs, &ssh(), &new_key("id_neu", Some("test123"))).unwrap();
        apply_ops(&fs, &ops).unwrap();
        assert_eq!(fs.names(), ["id_neu", "id_neu.pub"]);
        let r = row(&fs, "id_neu");
        assert_eq!((r.comment.as_str(), r.encrypted), ("neu", Some(true)));
        assert!(openssh::open(&text(&fs, "id_neu"), Some("test123")).is_ok());
    }

    #[test]
    fn create_refuses_taken_and_bad_names() {
        let fs = MemFs::with_dir(&ssh());
        fs.put(&ssh().join("id_da.pub"), b"x", SystemTime::UNIX_EPOCH);
        assert!(create_ops(&fs, &ssh(), &new_key("ID_DA", None)).is_err());
        for bad in ["", "a/b", "a:b", "config", "x.pub", "x.ppk", "x.old", "punkt.", "known_hosts", "x.bak", "x.tmp"] {
            assert!(valid_name(bad).is_err(), "{bad:?}");
        }
        assert!(valid_name("id_ed25519_neu").is_ok());
    }

    fn setup_pair(fs: &MemFs, name: &str, pass: Option<&str>, with_ppk: bool) {
        apply_ops(fs, &create_ops(fs, &ssh(), &new_key(name, pass)).unwrap()).unwrap();
        if with_ppk {
            let r = row(fs, name);
            apply_ops(fs, &ppk_ops(fs, &r, pass).unwrap()).unwrap();
        }
    }

    #[test]
    fn rename_moves_pub_and_ppk_and_removes_old() {
        let fs = MemFs::with_dir(&ssh());
        setup_pair(&fs, "id_alt", None, true);
        let edit = Edit { new_name: "id_neu".into(), comment: "Jörg Müller@PC".into(), old_pass: None, pass: PassChange::Keep };
        apply_ops(&fs, &edit_ops(&fs, &row(&fs, "id_alt"), &edit).unwrap()).unwrap();
        assert_eq!(fs.names(), ["id_neu", "id_neu.ppk", "id_neu.pub"]);
        let ppk = PrivateKey::from_ppk(text(&fs, "id_neu.ppk"), None).unwrap();
        assert_eq!(ppk.comment().as_str_lossy(), "Jörg Müller@PC");
        assert!(text(&fs, "id_neu.pub").ends_with(" Jörg Müller@PC\n"));
    }

    /// Neue Dateien mit privatem Schlüssel bekommen die Rechte des bisherigen, nicht die des Ordners
    #[test]
    fn new_files_take_rights_of_the_key() {
        let fs = MemFs::with_dir(&ssh());
        setup_pair(&fs, "id_alt", None, false);
        let like = |ops: &[FileOp], name: &str| ops.iter().find_map(|o| match o {
            FileOp::Write { path, like, .. } if *path == ssh().join(name) => Some(like.clone()),
            _ => None,
        });
        let old = Some(Some(ssh().join("id_alt")));
        assert_eq!(like(&ppk_ops(&fs, &row(&fs, "id_alt"), None).unwrap(), "id_alt.ppk"), old);
        apply_ops(&fs, &ppk_ops(&fs, &row(&fs, "id_alt"), None).unwrap()).unwrap();
        let edit = Edit { new_name: "id_neu".into(), comment: "c".into(), old_pass: None, pass: PassChange::Keep };
        let ops = edit_ops(&fs, &row(&fs, "id_alt"), &edit).unwrap();
        assert_eq!((like(&ops, "id_neu"), like(&ops, "id_neu.ppk")), (old.clone(), old));
    }

    #[test]
    fn rename_to_other_case_of_existing_is_taken() {
        let fs = MemFs::with_dir(&ssh());
        setup_pair(&fs, "id_a", None, false);
        setup_pair(&fs, "id_b", None, false);
        let edit = Edit { new_name: "ID_B".into(), comment: "neu".into(), old_pass: None, pass: PassChange::Keep };
        assert_eq!(edit_ops(&fs, &row(&fs, "id_a"), &edit).err(), Some(EditError::NameTaken));
        let own_case = Edit { new_name: "ID_A".into(), comment: "anders".into(), old_pass: None, pass: PassChange::Keep };
        apply_ops(&fs, &edit_ops(&fs, &row(&fs, "id_a"), &own_case).unwrap()).unwrap();
        assert_eq!(row(&fs, "id_a").comment, "anders", "nur Schreibweise: bleibt dieselbe Datei");
    }

    #[test]
    fn edit_needs_and_checks_old_pass() {
        let fs = MemFs::with_dir(&ssh());
        setup_pair(&fs, "id_zu", Some("test123"), false);
        let r = row(&fs, "id_zu");
        let mut edit = Edit { new_name: "id_zu".into(), comment: "c".into(), old_pass: None, pass: PassChange::Remove };
        assert_eq!(edit_ops(&fs, &r, &edit).err(), Some(EditError::NeedPassphrase));
        edit.old_pass = pw("falsch");
        assert_eq!(edit_ops(&fs, &r, &edit).err(), Some(EditError::WrongPassphrase));
        edit.old_pass = pw("test123");
        apply_ops(&fs, &edit_ops(&fs, &r, &edit).unwrap()).unwrap();
        assert_eq!(row(&fs, "id_zu").encrypted, Some(false));
        let set = Edit { new_name: "id_zu".into(), comment: "c".into(), old_pass: None, pass: PassChange::Set(Zeroizing::new("neu".into())) };
        apply_ops(&fs, &edit_ops(&fs, &row(&fs, "id_zu"), &set).unwrap()).unwrap();
        assert!(openssh::open(&text(&fs, "id_zu"), Some("neu")).is_ok());
        assert_eq!(edit_ops(&fs, &r, &Edit { new_name: "a/b".into(), comment: "c".into(), old_pass: pw("neu"), pass: PassChange::Keep }).err().map(|e| matches!(e, EditError::BadName(_))), Some(true));
    }

    #[test]
    fn ppk_ops_with_wrong_pass_writes_nothing() {
        let fs = MemFs::with_dir(&ssh());
        setup_pair(&fs, "id_zu", Some("test123"), false);
        let r = row(&fs, "id_zu");
        assert_eq!(ppk_ops(&fs, &r, Some("falsch")).err(), Some(EditError::WrongPassphrase));
        assert_eq!(ppk_ops(&fs, &r, None).err(), Some(EditError::NeedPassphrase));
        apply_ops(&fs, &ppk_ops(&fs, &r, Some("test123")).unwrap()).unwrap();
        assert!(PrivateKey::from_ppk(text(&fs, "id_zu.ppk"), Some("test123".into())).is_ok());
        assert_eq!(delete_paths(&row(&fs, "id_zu")).len(), 3);
    }

    #[test]
    fn puttygen_prefers_install_then_exe_dir() {
        let pf = PathBuf::from(r"C:\Program Files");
        let exe = PathBuf::from(r"D:\stick");
        let installed = pf.join("PuTTY").join("PUTTYGEN.EXE");
        let beside = exe.join("puttygen.exe");
        assert_eq!(find_puttygen(&exe, Some(&pf), &|p| p == installed || p == beside), Some(installed.clone()));
        assert_eq!(find_puttygen(&exe, Some(&pf), &|p| p == beside), Some(beside.clone()));
        assert_eq!(find_puttygen(&exe, None, &|p| p == beside), Some(beside));
        assert_eq!(find_puttygen(&exe, Some(&pf), &|_| false), None);
    }
}
