//! Den Ordner `.ssh` lesen: Dateien zu Schlüsseln zusammenfassen, Spalten und Warnungen je Zeile.
//! Liest nur, fasst nichts an.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ssh_key::PublicKey;
use zeroize::Zeroizing;

use super::files::KeyFs;
use super::known_hosts::{self, KnownHost};
use super::config_edit::{self, ConfigFile};
use super::{config, openssh, ppk};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    /// Privater Schlüssel da (mit oder ohne `.pub`)
    Pair,
    PublicOnly,
    PuttyOnly,
    /// Privater Schlüssel, aber weder er noch eine `.pub` verraten den öffentlichen Teil
    Unreadable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Putty {
    Missing,
    Present,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warning {
    PubMissing,
    PubMismatch,
    PpkStale,
    OthersCanRead,
    NotInConfig,
}

impl Warning {
    // Remoteject: die Ansicht setzt die Texte zweisprachig selbst (`tabs::ssh_keys::warning_text`)
    #[allow(dead_code)]
    pub fn text(&self) -> &'static str {
        match self {
            Warning::PubMissing => ".pub fehlt",
            Warning::PubMismatch => ".pub passt nicht",
            Warning::PpkStale => "PuTTY-Datei veraltet",
            Warning::OthersCanRead => "für andere lesbar",
            Warning::NotInConfig => "nicht in config",
        }
    }
}

/// Eine Zeile der Tabelle
#[derive(Clone, Debug)]
pub struct KeyRow {
    pub name: String,
    /// Ordner, in dem die Dateien liegen
    pub folder: PathBuf,
    pub private: Option<PathBuf>,
    pub public: Option<PathBuf>,
    pub ppk: Option<PathBuf>,
    pub kind: KeyKind,
    pub algorithm: String,
    pub comment: String,
    pub encrypted: Option<bool>,
    /// Privater Schlüssel im alten PEM-Format
    pub pem: bool,
    pub putty: Putty,
    pub hosts: Vec<String>,
    pub sha256: Option<String>,
    /// Öffentlicher Schlüssel als Zeile für `authorized_keys`, falls bekannt
    pub authorized: Option<String>,
    pub created: Option<SystemTime>,
    pub warnings: Vec<Warning>,
}

/// Ergebnis eines Lesedurchgangs
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub dir: PathBuf,
    pub missing_dir: bool,
    pub rows: Vec<KeyRow>,
    pub known: Vec<KnownHost>,
    pub known_path: PathBuf,
    /// Die `config` zum Bearbeiten, leer und `exists: false`, wenn es sie nicht gibt
    pub config: ConfigFile,
    pub config_path: PathBuf,
    /// Übrig gebliebene Zwischendateien (`*.keys-new`, `*.keys-old`); in `.ssh` der Name,
    /// in weiteren Ordnern der volle Pfad
    pub leftovers: Vec<String>,
    /// Weitere Schlüsselordner, die sich nicht lesen ließen (fehlen oder nicht erreichbar)
    pub unreachable: Vec<PathBuf>,
}

/// Höchstens so viel wird von jeder Datei gelesen
const HEAD: usize = 64 * 1024;

/// Dateien, die nie als Schlüssel erscheinen
fn ignored(name: &str) -> bool {
    let lower = name.to_lowercase();
    ["config", "known_hosts", "authorized_keys", "authorized_keys2", "environment"].contains(&lower.as_str())
        || [".old", ".keys-new", ".keys-old", ".bak", ".tmp"].iter().any(|e| lower.ends_with(e))
}

/// Kopf einer Datei als Text ohne BOM und CR; genullt, sobald er verworfen wird (private Schlüssel)
fn text(fs: &dyn KeyFs, path: &Path) -> Option<Zeroizing<String>> {
    let bytes = Zeroizing::new(fs.read_head(path, HEAD).ok()?);
    Some(Zeroizing::new(String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}').replace('\r', "")))
}

/// Was zu einem Namen gehört
#[derive(Default)]
struct Group {
    name: String,
    private: Option<(PathBuf, Option<SystemTime>, Zeroizing<String>)>,
    public: Option<(PathBuf, Option<SystemTime>)>,
    ppk: Option<(PathBuf, Option<SystemTime>)>,
}

/// Liest nur `.ssh` (für Tests)
#[cfg(test)]
pub fn scan(fs: &dyn KeyFs, dir: &Path, home: &Path, user: &str) -> Scan {
    scan_all(fs, dir, &[], home, user)
}

/// Liest `.ssh` (dort auch `config` und `known_hosts`) und weitere Schlüsselordner. Zeilen erst aus
/// `.ssh`, dann je Ordner in Listenreihenfolge, darin nach Name. Ein Ordner, der sich nicht lesen
/// lässt, landet in `unreachable`, die anderen werden trotzdem gelesen.
pub fn scan_all(fs: &dyn KeyFs, ssh_dir: &Path, extra: &[PathBuf], home: &Path, user: &str) -> Scan {
    let known_path = ssh_dir.join("known_hosts");
    let config_path = ssh_dir.join("config");
    let mut out = Scan { dir: ssh_dir.to_path_buf(), known_path: known_path.clone(), config_path: config_path.clone(), ..Default::default() };
    let uses = config::parse_config(fs, ssh_dir, home, user);
    // Fehlt .ssh, gibt es dort nichts zu lesen; die weiteren Ordner kommen trotzdem dran
    if let Err(e) = read_folder(fs, ssh_dir, true, &uses, &mut out) {
        out.missing_dir = e.kind() == std::io::ErrorKind::NotFound;
    }
    for dir in extra {
        if read_folder(fs, dir, false, &uses, &mut out).is_err() {
            out.unreachable.push(dir.clone());
        }
    }
    if let Some(t) = text_full(fs, &known_path) {
        out.known = known_hosts::parse_known_hosts(&t);
    }
    out.config = config_edit::from_bytes(fs.read_head(&config_path, 16 << 20).ok());
    out
}

/// Welche weiteren Ordner antworten innerhalb von `limit`? Jeder wird in eigenem Faden gefragt;
/// ein Ordner, dessen letzte Abfrage noch hängt (`pending`), gilt sofort als nicht erreichbar.
pub fn probe_folders(fs: std::sync::Arc<dyn KeyFs>, extra: &[PathBuf], limit: std::time::Duration, pending: &std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut asked = Vec::new();
    let mut gone = Vec::new();
    for (i, dir) in extra.iter().enumerate() {
        let id = norm(dir);
        if !pending.lock().unwrap().insert(id.clone()) {
            gone.push(i);
            continue;
        }
        asked.push(i);
        let (fs, dir, tx, pending) = (fs.clone(), dir.clone(), tx.clone(), pending.clone());
        std::thread::spawn(move || {
            let ok = fs.list(&dir).is_ok();
            pending.lock().unwrap().remove(&id);
            let _ = tx.send((i, ok));
        });
    }
    drop(tx);
    let deadline = std::time::Instant::now() + limit;
    let mut answered = std::collections::HashMap::new();
    while answered.len() < asked.len() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok((i, ok)) => {
                answered.insert(i, ok);
            }
            Err(_) => break,
        }
    }
    let mut ok = Vec::new();
    let mut not = Vec::new();
    for (i, dir) in extra.iter().enumerate() {
        if answered.get(&i) == Some(&true) {
            ok.push(dir.clone());
        } else if asked.contains(&i) || gone.contains(&i) {
            not.push(dir.clone());
        }
    }
    (ok, not)
}

/// Einen Ordner flach lesen und seine Zeilen (nach Name sortiert) an `out.rows` hängen
fn read_folder(fs: &dyn KeyFs, dir: &Path, is_ssh: bool, uses: &[config::HostUse], out: &mut Scan) -> std::io::Result<()> {
    let files = fs.list(dir)?;
    let mut groups: std::collections::BTreeMap<String, Group> = Default::default();
    for f in &files {
        let lower_name = f.name.to_lowercase();
        if lower_name.ends_with(".keys-new") || lower_name.ends_with(".keys-old") {
            out.leftovers.push(if is_ssh { f.name.clone() } else { dir.join(&f.name).to_string_lossy().into_owned() });
            continue;
        }
        if ignored(&f.name) {
            continue;
        }
        let path = dir.join(&f.name);
        let lower = f.name.to_lowercase();
        let mut private_text = None;
        let (base, slot) = if lower.ends_with(".pub") {
            (&f.name[..f.name.len() - 4], 1)
        } else if lower.ends_with(".ppk") {
            (&f.name[..f.name.len() - 4], 2)
        } else {
            match text(fs, &path) {
                Some(t) if openssh::describe(&t).is_some() => {
                    private_text = Some(t);
                    (f.name.as_str(), 0)
                }
                _ => continue,
            }
        };
        let g = groups.entry(base.to_lowercase()).or_default();
        if g.name.is_empty() || slot == 0 {
            g.name = base.to_string();
        }
        match slot {
            0 => g.private = Some((path.clone(), f.modified, private_text.unwrap_or_default())),
            1 => g.public = Some((path, f.modified)),
            _ => g.ppk = Some((path, f.modified)),
        }
    }
    let mut rows: Vec<KeyRow> = groups.into_values().filter_map(|g| row(fs, g, uses)).collect();
    rows.sort_by_key(|r| r.name.to_lowercase());
    for r in &mut rows {
        r.folder = dir.to_path_buf();
    }
    out.rows.extend(rows);
    Ok(())
}

/// `known_hosts` ganz, sie ist meist klein (Grenze 16 MiB)
fn text_full(fs: &dyn KeyFs, path: &Path) -> Option<String> {
    fs.read_head(path, 16 << 20).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn row(fs: &dyn KeyFs, g: Group, uses: &[config::HostUse]) -> Option<KeyRow> {
    let described = g.private.as_ref().and_then(|(_, _, t)| openssh::describe(t));
    let pub_key = g.public.as_ref().and_then(|(p, _)| text(fs, p)).and_then(|t| PublicKey::from_openssh(t.trim()).ok());
    let header = g.ppk.as_ref().and_then(|(p, _)| text(fs, p)).and_then(|t| ppk::ppk_header(&t));
    if g.private.is_none() && pub_key.is_none() && header.is_none() {
        return None;
    }
    let public = described.as_ref().and_then(|d| d.public.clone()).or_else(|| pub_key.clone());
    let kind = match (&g.private, &public, &g.public) {
        (Some(_), Some(_), _) => KeyKind::Pair,
        (Some(_), None, _) => KeyKind::Unreadable,
        (None, _, Some(_)) => KeyKind::PublicOnly,
        (None, _, None) => KeyKind::PuttyOnly,
    };
    // Kommentar: .pub, sonst der unverschlüsselte private Schlüssel, sonst der PPK-Kopf
    let private_comment = || g.private.as_ref().and_then(|(_, _, t)| openssh::open(t, None).ok()).map(|k| k.comment().as_str_lossy().to_string());
    let comment = pub_key
        .as_ref()
        .map(|k| k.comment().as_str_lossy().to_string())
        .filter(|c| !c.is_empty())
        .or_else(private_comment)
        .or_else(|| header.as_ref().map(|h| h.comment.clone()))
        .unwrap_or_default();
    let algorithm = described
        .as_ref()
        .map(|d| d.algorithm.clone())
        .or_else(|| public.as_ref().map(openssh::algorithm_label))
        .or_else(|| header.as_ref().map(|h| h.algorithm.clone()))
        .unwrap_or_else(|| "unbekannt".into());
    let encrypted = match &described {
        Some(d) => Some(d.encrypted),
        None if kind == KeyKind::PuttyOnly => header.as_ref().map(|h| h.encrypted),
        None => None,
    };
    let pem = g.private.as_ref().is_some_and(|(_, _, t)| openssh::is_pem(t));
    let private_time = g.private.as_ref().and_then(|p| p.1);
    let putty = match (&g.ppk, private_time) {
        (None, _) => Putty::Missing,
        (Some((_, Some(ppk_time))), Some(pt)) if *ppk_time < pt => Putty::Stale,
        _ => Putty::Present,
    };
    let mut warnings = Vec::new();
    let mut hosts = Vec::new();
    if let Some((path, _, _)) = &g.private {
        hosts = config::hosts_for(uses, path);
        match (&g.public, &pub_key, &described.as_ref().and_then(|d| d.public.clone())) {
            (None, _, _) => warnings.push(Warning::PubMissing),
            (Some(_), Some(p), Some(d)) if p.key_data() != d.key_data() => warnings.push(Warning::PubMismatch),
            (Some(_), None, _) => warnings.push(Warning::PubMismatch),
            _ => {}
        }
        if putty == Putty::Stale {
            warnings.push(Warning::PpkStale);
        }
        if fs.others_can_read(path) == Some(true) {
            warnings.push(Warning::OthersCanRead);
        }
        if kind == KeyKind::Pair && hosts.is_empty() {
            warnings.push(Warning::NotInConfig);
        }
    }
    Some(KeyRow {
        folder: PathBuf::new(),
        name: g.name,
        created: private_time.or(g.public.as_ref().and_then(|p| p.1)).or(g.ppk.as_ref().and_then(|p| p.1)),
        private: g.private.map(|p| p.0),
        public: g.public.map(|p| p.0),
        ppk: g.ppk.map(|p| p.0),
        kind,
        algorithm,
        comment,
        encrypted,
        pem,
        putty,
        hosts,
        sha256: public.as_ref().map(openssh::sha256),
        authorized: pub_key.as_ref().or(public.as_ref()).map(openssh::authorized_line),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sshkeys::files::mem::MemFs;
    use crate::sshkeys::openssh::tests::testdata;
    use crate::sshkeys::openssh::{self, KeyType};
    use std::time::Duration;

    fn home() -> PathBuf {
        PathBuf::from(r"C:\Users\t")
    }
    fn ssh() -> PathBuf {
        home().join(".ssh")
    }
    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn put(fs: &MemFs, name: &str, data: &str, secs: u64) {
        fs.put(&ssh().join(name), data.as_bytes(), t(secs));
    }

    fn run(fs: &MemFs) -> Scan {
        scan(fs, &ssh(), &home(), "t")
    }

    fn row<'a>(s: &'a Scan, name: &str) -> &'a KeyRow {
        s.rows.iter().find(|r| r.name == name).unwrap_or_else(|| panic!("{name} fehlt in {:?}", s.rows.iter().map(|r| &r.name).collect::<Vec<_>>()))
    }

    fn keys_dir() -> PathBuf {
        PathBuf::from(r"D:\Keys")
    }

    fn put_in(fs: &MemFs, dir: &Path, name: &str, data: &str) {
        fs.put(&dir.join(name), data.as_bytes(), t(10));
    }

    #[test]
    fn same_name_in_two_folders() {
        let fs = MemFs::with_dir(&ssh());
        fs.add_dir(&keys_dir());
        for d in [ssh(), keys_dir()] {
            put_in(&fs, &d, "id_a", &testdata("wegwerf"));
            put_in(&fs, &d, "id_a.pub", &testdata("wegwerf.pub"));
        }
        let s = scan_all(&fs, &ssh(), &[keys_dir()], &home(), "t");
        assert_eq!(s.rows.len(), 2);
        assert_eq!((s.rows[0].folder.as_path(), s.rows[1].folder.as_path()), (ssh().as_path(), keys_dir().as_path()));
        assert_eq!(s.rows[1].private.as_deref(), Some(keys_dir().join("id_a").as_path()));
    }

    #[test]
    fn unreachable_folder_keeps_others() {
        let share = PathBuf::from(r"\\srv\keys");
        let mut fs = MemFs::with_dir(&ssh());
        fs.fail_list = vec![share.clone()];
        put(&fs, "id_a", &testdata("wegwerf"), 10);
        let s = scan_all(&fs, &ssh(), &[share.clone()], &home(), "t");
        assert_eq!(s.unreachable, [share]);
        assert_eq!(s.rows.len(), 1);
    }

    #[test]
    fn missing_extra_folder_is_hint() {
        let fs = MemFs::with_dir(&ssh());
        let s = scan_all(&fs, &ssh(), &[keys_dir()], &home(), "t");
        assert_eq!(s.unreachable, [keys_dir()]);
        assert!(!s.missing_dir);
    }

    #[test]
    fn hosts_for_key_in_other_folder() {
        let dir = PathBuf::from(r"D:\Meine Keys");
        let fs = MemFs::with_dir(&ssh());
        fs.add_dir(&dir);
        put(&fs, "config", "Host srv\n    IdentityFile \"D:\\Meine Keys\\id_b\"\n", 10);
        put_in(&fs, &dir, "id_b", &testdata("wegwerf"));
        put_in(&fs, &dir, "id_b.pub", &testdata("wegwerf.pub"));
        let s = scan_all(&fs, &ssh(), &[dir], &home(), "t");
        assert_eq!(s.rows[0].hosts, ["srv"]);
        assert!(!s.rows[0].warnings.contains(&Warning::NotInConfig), "{:?}", s.rows[0].warnings);
    }

    #[test]
    fn missing_ssh_still_reads_extras() {
        let fs = MemFs::with_dir(&keys_dir());
        put_in(&fs, &keys_dir(), "id_a", &testdata("wegwerf"));
        let s = scan_all(&fs, &ssh(), &[keys_dir()], &home(), "t");
        assert!(s.missing_dir);
        assert_eq!(s.rows.len(), 1);
    }

    #[test]
    fn slow_folder_does_not_hold_scan() {
        use std::sync::{Arc, Mutex};
        let share = PathBuf::from(r"\\srv\keys");
        let mut fs = MemFs::with_dir(&ssh());
        fs.add_dir(&keys_dir());
        fs.slow_list = vec![(share.clone(), Duration::from_millis(1500))];
        let fs: Arc<dyn KeyFs> = Arc::new(fs);
        let pending = Arc::new(Mutex::new(Default::default()));
        let begin = std::time::Instant::now();
        let (ok, gone) = probe_folders(fs.clone(), &[share.clone(), keys_dir()], Duration::from_millis(150), &pending);
        assert!(begin.elapsed() < Duration::from_millis(800), "{:?}", begin.elapsed());
        assert_eq!((ok, gone.clone()), (vec![keys_dir()], vec![share.clone()]));
        let again = std::time::Instant::now();
        let (_, gone2) = probe_folders(fs, &[share.clone()], Duration::from_millis(150), &pending);
        assert!(again.elapsed() < Duration::from_millis(100), "noch hängende Abfrage wird nicht wiederholt: {:?}", again.elapsed());
        assert_eq!(gone2, [share]);
    }

    #[test]
    fn hosts_for_unc_key_with_slashes() {
        let share = PathBuf::from(r"\\srv\keys");
        let fs = MemFs::with_dir(&ssh());
        fs.add_dir(&share);
        put(&fs, "config", "Host srv\n    IdentityFile //srv/keys/id_a\n", 10);
        put_in(&fs, &share, "id_a", &testdata("wegwerf"));
        put_in(&fs, &share, "id_a.pub", &testdata("wegwerf.pub"));
        let s = scan_all(&fs, &ssh(), &[share], &home(), "t");
        assert_eq!(s.rows[0].hosts, ["srv"]);
    }

    #[test]
    fn extra_leftover_has_full_path() {
        let fs = MemFs::with_dir(&ssh());
        fs.add_dir(&keys_dir());
        put_in(&fs, &keys_dir(), "id_a.keys-old", "x");
        let s = scan_all(&fs, &ssh(), &[keys_dir()], &home(), "t");
        assert_eq!(s.leftovers, [r"D:\Keys\id_a.keys-old"]);
    }

    #[test]
    fn pairs_and_lonely_files() {
        let fs = MemFs::with_dir(&ssh());
        put(&fs, "id_a", &testdata("wegwerf"), 10);
        put(&fs, "id_a.pub", &testdata("wegwerf.pub"), 10);
        put(&fs, "nur_pub.pub", &testdata("wegwerf-rsa.pub"), 10);
        put(&fs, "nur_putty.ppk", "PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: none\nComment: p\n", 10);
        put(&fs, "alt_pem", "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00\n\nAAAA\n-----END RSA PRIVATE KEY-----\n", 10);
        let s = run(&fs);
        let names: Vec<&str> = s.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["alt_pem", "id_a", "nur_pub", "nur_putty"]);
        let a = row(&s, "id_a");
        assert_eq!((a.kind, a.algorithm.as_str(), a.comment.as_str(), a.encrypted), (KeyKind::Pair, "ED25519", "wegwerf", Some(false)));
        assert_eq!(a.sha256.as_deref(), Some("SHA256:KJHBhvx1K+ynB7WTtHqHsrfgovqVxF0TijDJPNgv7dM"));
        assert_eq!(a.authorized.as_deref(), Some(testdata("wegwerf.pub").trim_end()));
        assert_eq!((row(&s, "nur_pub").kind, row(&s, "nur_pub").algorithm.as_str()), (KeyKind::PublicOnly, "RSA 2048"));
        let p = row(&s, "nur_putty");
        assert_eq!((p.kind, p.comment.as_str(), p.putty), (KeyKind::PuttyOnly, "p", Putty::Present));
        let pem = row(&s, "alt_pem");
        assert_eq!((pem.kind, pem.encrypted), (KeyKind::Unreadable, Some(true)));
    }

    #[test]
    fn ignores_config_known_hosts_and_garbage() {
        let fs = MemFs::with_dir(&ssh());
        for name in ["config", "known_hosts", "known_hosts.old", "authorized_keys", "id_a.keys-new", "notizen.txt"] {
            put(&fs, name, "Host x", 10);
        }
        fs.put(&ssh().join("riesig"), &vec![0u8; 50 << 20], t(10));
        let s = run(&fs);
        assert!(s.rows.is_empty(), "{:?}", s.rows.iter().map(|r| &r.name).collect::<Vec<_>>());
        let riesig = fs.reads.lock().unwrap().iter().filter(|(p, _)| p.ends_with("riesig")).map(|(_, m)| *m).max();
        assert_eq!(riesig, Some(65536));
    }

    #[test]
    fn crlf_and_bom_are_read_like_lf() {
        let fs = MemFs::with_dir(&ssh());
        put(&fs, "id_w", &format!("\u{feff}{}", testdata("wegwerf").replace('\n', "\r\n")), 10);
        put(&fs, "id_w.pub", &format!("\u{feff}{}", testdata("wegwerf.pub").replace('\n', "\r\n")), 10);
        let s = run(&fs);
        let w = row(&s, "id_w");
        assert_eq!((w.kind, w.comment.as_str()), (KeyKind::Pair, "wegwerf"));
        assert!(!w.warnings.contains(&Warning::PubMismatch), "{:?}", w.warnings);
    }

    #[test]
    fn warnings_per_row() {
        let mut fs = MemFs::with_dir(&ssh());
        fs.others.insert(ssh().join("id_offen"));
        put(&fs, "config", "Host srv\n  IdentityFile ~/.ssh/id_genutzt\n", 1);
        put(&fs, "id_ohne_pub", &testdata("wegwerf"), 10);
        put(&fs, "id_falsch", &testdata("wegwerf"), 10);
        put(&fs, "id_falsch.pub", &testdata("wegwerf-rsa.pub"), 10);
        put(&fs, "id_alt", &testdata("wegwerf"), 20);
        put(&fs, "id_alt.pub", &testdata("wegwerf.pub"), 20);
        put(&fs, "id_alt.ppk", "PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: none\nComment: wegwerf\n", 10);
        put(&fs, "id_offen", &testdata("wegwerf"), 10);
        put(&fs, "id_offen.pub", &testdata("wegwerf.pub"), 10);
        put(&fs, "id_genutzt", &testdata("wegwerf"), 10);
        put(&fs, "id_genutzt.pub", &testdata("wegwerf.pub"), 10);
        let s = run(&fs);
        assert!(row(&s, "id_ohne_pub").warnings.contains(&Warning::PubMissing));
        assert!(row(&s, "id_falsch").warnings.contains(&Warning::PubMismatch));
        assert_eq!(row(&s, "id_alt").putty, Putty::Stale);
        assert!(row(&s, "id_alt").warnings.contains(&Warning::PpkStale));
        assert!(row(&s, "id_offen").warnings.contains(&Warning::OthersCanRead));
        assert!(row(&s, "id_offen").warnings.contains(&Warning::NotInConfig));
        let used = row(&s, "id_genutzt");
        assert_eq!(used.hosts, ["srv"]);
        assert!(used.warnings.is_empty(), "{:?}", used.warnings);
    }

    #[test]
    fn encrypted_key_shows_type_and_pub_comment() {
        let fs = MemFs::with_dir(&ssh());
        let key = openssh::generate(KeyType::Ed25519, "aus pub").unwrap();
        let (private, public) = openssh::encode(&key, Some("test123")).unwrap();
        put(&fs, "id_zu", &private, 10);
        put(&fs, "id_zu.pub", &public, 10);
        let s = run(&fs);
        let z = row(&s, "id_zu");
        assert_eq!((z.algorithm.as_str(), z.comment.as_str(), z.encrypted), ("ED25519", "aus pub", Some(true)));
    }

    #[test]
    fn leftovers_are_reported() {
        let fs = MemFs::with_dir(&ssh());
        put(&fs, "id_a.keys-old", &testdata("wegwerf"), 10);
        put(&fs, "config.keys-new", "Host x", 10);
        let mut left = run(&fs).leftovers;
        left.sort();
        assert_eq!(left, ["config.keys-new", "id_a.keys-old"]);
    }

    #[test]
    fn private_key_is_read_once() {
        let fs = MemFs::with_dir(&ssh());
        put(&fs, "id_a", &testdata("wegwerf"), 10);
        put(&fs, "id_a.pub", &testdata("wegwerf.pub"), 10);
        run(&fs);
        let reads = fs.reads.lock().unwrap().iter().filter(|(p, _)| p.ends_with("id_a")).count();
        assert_eq!(reads, 1);
    }

    #[test]
    fn missing_dir_gives_empty_scan() {
        let fs = MemFs::default();
        let s = run(&fs);
        assert!(s.missing_dir && s.rows.is_empty());
        assert_eq!(s.known_path, ssh().join("known_hosts"));
    }

    #[test]
    fn known_hosts_are_read_along() {
        let fs = MemFs::with_dir(&ssh());
        let line = testdata("wegwerf.pub");
        let kh = line.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
        put(&fs, "known_hosts", &format!("srv {kh}\n"), 1);
        assert_eq!(run(&fs).known.len(), 1);
        assert!(!run(&fs).config.exists);
        put(&fs, "config", "Host srv\n  HostName 192.0.2.1\n", 1);
        let c = run(&fs).config;
        assert_eq!((c.exists, c.blocks[0].host_name.as_str()), (true, "192.0.2.1"));
    }
}
