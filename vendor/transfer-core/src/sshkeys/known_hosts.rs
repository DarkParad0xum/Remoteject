//! `known_hosts` im Format von OpenSSH: Hostschlüssel beim Verbinden prüfen und merken, Einträge
//! anzeigen und einzelne Zeilen löschen, wenn ein Server einen neuen Schlüssel hat. Vorher wird die alte Datei als `known_hosts.old` gesichert, wie bei `ssh-keygen -R`.

use std::path::Path;

use russh::keys::ssh_key::PublicKey;
use zeroize::Zeroizing;

use super::files::{FileOp, KeyFs, apply_ops};
use super::openssh;
use crate::i18n::{tr, trf};

/// Schlüssel, den ein Server beim Verbinden gezeigt hat
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKey {
    pub host: String,
    pub port: u16,
    /// "<typ> <base64>"
    pub key: String,
    pub sha256: String,
}

impl HostKey {
    pub fn new(host: &str, port: u16, key: &PublicKey) -> HostKey {
        let line = key.to_openssh().unwrap_or_default();
        HostKey { host: host.to_string(), port, key: line.split_whitespace().take(2).collect::<Vec<_>>().join(" "), sha256: openssh::sha256(key) }
    }

    /// Schreibweise in der Datei: ein anderer Port als 22 gehört zum Namen
    pub fn name(&self) -> String {
        let host = self.host.to_lowercase();
        if self.port == 22 { host } else { format!("[{host}]:{}", self.port) }
    }

    fn algorithm(&self) -> &str {
        self.key.split(' ').next().unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Known,
    /// Für den Host steht ein anderer Schlüssel in der Datei, gleich welcher Art: Wer die Verbindung
    /// abfängt, könnte sonst mit einer anderen Art die Warnung umgehen
    Changed,
    Revoked,
    Unknown,
}

/// Zerlegte Zeile: Markierung, Hosts, Typ, Base64
fn fields(line: &str) -> Option<(Option<&str>, &str, &str, &str)> {
    let line = line.trim_start_matches('\u{feff}').trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let mut words = line.split_whitespace();
    let mut hosts = words.next()?;
    let mut marker = None;
    if hosts.starts_with('@') {
        marker = Some(hosts);
        hosts = words.next()?;
    }
    Some((marker, hosts, words.next()?, words.next()?))
}

/// `|1|salt|hash`: HMAC-SHA1 über den Namen
fn hashed_match(entry: &str, name: &str) -> bool {
    use russh::keys::ssh_key::encoding::base64::{Base64, Encoding};
    let Some((salt, hash)) = entry.strip_prefix("|1|").and_then(|r| r.split_once('|')) else { return false };
    let (Ok(salt), Ok(hash)) = (Base64::decode_vec(salt), Base64::decode_vec(hash)) else { return false };
    ring::hmac::verify(&ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &salt), name.as_bytes(), &hash).is_ok()
}

/// Gilt die Hostspalte für `name`? Muster mit `*` und `?`, `!` schließt aus.
fn hosts_match(hosts: &str, name: &str) -> bool {
    let mut hit = false;
    for entry in hosts.split(',') {
        if let Some(not) = entry.strip_prefix('!') {
            if super::config::glob(not, name) {
                return false;
            }
        } else if entry.starts_with('|') {
            hit |= hashed_match(entry, name);
        } else {
            hit |= super::config::glob(entry, name);
        }
    }
    hit
}

/// Den Schlüssel eines Servers gegen den Inhalt der Datei prüfen. Ein Widerruf gewinnt immer, sonst
/// genügt eine passende Zeile. `@cert-authority` zählt nicht, Zertifikate prüft der Kern nicht.
pub fn check(text: &str, seen: &HostKey) -> Verdict {
    let name = seen.name();
    let mut verdict = Verdict::Unknown;
    for (marker, hosts, kind, data) in text.lines().filter_map(fields) {
        if !hosts_match(hosts, &name) {
            continue;
        }
        let same = seen.key.split_once(' ') == Some((kind, data));
        match marker {
            Some("@revoked") if same => return Verdict::Revoked,
            Some(_) => {}
            None if same => verdict = Verdict::Known,
            None if verdict == Verdict::Unknown => verdict = Verdict::Changed,
            None => {}
        }
    }
    verdict
}

/// Datei als Text, leer wenn es sie nicht gibt
pub fn read(fs: &dyn KeyFs, path: &Path) -> Result<String, String> {
    match fs.read_head(path, 16 << 20) {
        Ok(b) => Ok(String::from_utf8_lossy(&b).into_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(trf("%s could not be read: %s", &["known_hosts", &e.to_string()])),
    }
}

/// Neuer Inhalt mit `seen`. Ein alter Schlüssel derselben Art gilt für diesen Host danach nicht
/// mehr: Der Name fällt aus seiner Zeile, eine Zeile ohne Namen verschwindet. Muster bleiben, sie
/// gelten auch für andere Hosts.
fn with_key(text: &str, seen: &HostKey) -> String {
    let name = seen.name();
    let mut out = String::with_capacity(text.len() + 200);
    for seg in text.split_inclusive('\n') {
        let old = fields(seg).filter(|(marker, hosts, kind, data)| marker.is_none() && *kind == seen.algorithm() && seen.key.split_once(' ') != Some((*kind, *data)) && hosts_match(hosts, &name));
        let Some((_, hosts, ..)) = old else {
            out.push_str(seg);
            continue;
        };
        let rest: Vec<&str> = hosts.split(',').filter(|e| !(e.eq_ignore_ascii_case(&name) || hashed_match(e, &name))).collect();
        if !rest.is_empty() {
            out.push_str(&seg.replacen(hosts, &rest.join(","), 1));
        }
    }
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(eol);
    }
    out.push_str(&format!("{name} {}{eol}", seen.key));
    out
}

/// Schlüssel merken. Steht er schon da, bleibt die Datei, wie sie ist. Wird ein alter ersetzt,
/// kommt der alte Stand nach `known_hosts.old`.
pub fn learn(fs: &dyn KeyFs, path: &Path, seen: &HostKey) -> Result<(), String> {
    let text = read(fs, path)?;
    let verdict = check(&text, seen);
    if verdict == Verdict::Known {
        return Ok(());
    }
    let mut ops = Vec::new();
    if verdict == Verdict::Changed {
        ops.push(FileOp::Write { path: path.with_file_name("known_hosts.old"), data: Zeroizing::new(text.clone().into_bytes()), like: Some(path.to_path_buf()) });
    }
    ops.push(FileOp::Write { path: path.to_path_buf(), data: Zeroizing::new(with_key(&text, seen).into_bytes()), like: None });
    apply_ops(fs, &ops)
}

/// Eine Zeile der Datei
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHost {
    /// Zeilennummer ab 0, über alle Zeilen der Datei gezählt
    pub line_no: usize,
    /// Die Zeile ohne Zeilenende
    pub raw: String,
    /// Muster wie in der Datei, "gehasht" bei `|1|...`
    pub hosts: String,
    pub marker: Option<String>,
    pub algorithm: String,
    pub sha256: String,
}

/// Alle Einträge; Leer- und `#`-Zeilen fehlen, unlesbare stehen mit "unbekannt" da, damit man
/// sie löschen kann.
pub fn parse_known_hosts(text: &str) -> Vec<KnownHost> {
    let mut out = Vec::new();
    for (line_no, line) in text.trim_start_matches('\u{feff}').split('\n').enumerate() {
        let raw = line.trim_end_matches('\r');
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut words = trimmed.split_whitespace();
        let mut first = words.next().unwrap_or_default();
        let marker = if first.starts_with('@') {
            let m = first.to_string();
            first = words.next().unwrap_or_default();
            Some(m)
        } else {
            None
        };
        let hosts = if first.starts_with("|1|") { tr("hashed") } else { first.to_string() };
        let public = match (words.next(), words.next()) {
            (Some(kind), Some(data)) => PublicKey::from_openssh(&format!("{kind} {data}")).ok(),
            _ => None,
        };
        let (algorithm, sha256) = match &public {
            Some(k) => (openssh::algorithm_label(k), openssh::sha256(k)),
            None => (tr("unknown"), String::new()),
        };
        out.push(KnownHost { line_no, raw: raw.to_string(), hosts, marker, algorithm, sha256 });
    }
    out
}

/// Löscht die Zeile `entry`. Die Datei wird dafür neu gelesen: steht die Zeile nicht mehr
/// unverändert an ihrer Stelle, wird verweigert. Einträge mit `@cert-authority` oder `@revoked`
/// werden nie gelöscht. Die alte Datei kommt nach `known_hosts.old`, Zeilenenden bleiben.
pub fn remove_entry(fs: &dyn KeyFs, path: &Path, entry: &KnownHost) -> Result<(), String> {
    if entry.marker.is_some() {
        return Err(trf("Entries with %s are not deleted", &[entry.marker.as_deref().unwrap_or_default()]));
    }
    let old = fs.read_head(path, 16 << 20).map_err(|e| trf("%s could not be read: %s", &["known_hosts", &e.to_string()]))?;
    let text = String::from_utf8_lossy(&old).into_owned();
    let segments: Vec<&str> = text.split_inclusive('\n').collect();
    let same = segments.get(entry.line_no).is_some_and(|l| l.trim_start_matches('\u{feff}').trim_end_matches('\n').trim_end_matches('\r') == entry.raw);
    if !same {
        return Err(tr("known_hosts has changed, please read it again"));
    }
    let new: String = segments.iter().enumerate().filter(|(i, _)| *i != entry.line_no).map(|(_, l)| *l).collect();
    let backup = path.with_file_name("known_hosts.old");
    apply_ops(
        fs,
        &[
            FileOp::Write { path: backup, data: Zeroizing::new(old), like: Some(path.to_path_buf()) },
            FileOp::Write { path: path.to_path_buf(), data: Zeroizing::new(new.into_bytes()), like: None },
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sshkeys::files::mem::MemFs;
    use crate::sshkeys::openssh::tests::testdata;
    use std::path::PathBuf;
    use std::time::SystemTime;

    /// "<typ> <base64>" eines Wegwerfschlüssels
    fn key(name: &str) -> String {
        testdata(name).split_whitespace().take(2).collect::<Vec<_>>().join(" ")
    }

    fn sample(eol: &str) -> String {
        let (e, r) = (key("wegwerf.pub"), key("wegwerf-rsa.pub"));
        [
            "# Kommentar".to_string(),
            format!("a.example,10.0.0.1 {e}"),
            String::new(),
            format!("|1|c2FsdA==|aGFzaA== {r}"),
            format!("[srv]:2222 {e} kommentar"),
            format!("@revoked * {r}"),
            "kaputt".to_string(),
        ]
        .join(eol)
            + eol
    }

    fn path() -> PathBuf {
        PathBuf::from(r"C:\Users\t\.ssh\known_hosts")
    }

    fn seen(host: &str, port: u16, file: &str) -> HostKey {
        HostKey::new(host, port, &PublicKey::from_openssh(&testdata(file)).unwrap())
    }

    /// Zweiter ED25519-Schlüssel, für "geändert"
    fn other() -> String {
        openssh::generate(openssh::KeyType::Ed25519, "").unwrap().public_key().to_openssh().unwrap().trim().to_string()
    }

    #[test]
    fn check_knows_names_ports_patterns_and_hashes() {
        use russh::keys::ssh_key::encoding::base64::{Base64, Encoding};
        let e = key("wegwerf.pub");
        let ok = |line: &str, host: &str, port: u16| check(&format!("# x\r\n{line} {e}\r\n"), &seen(host, port, "wegwerf.pub"));
        assert_eq!(ok("a.example,10.0.0.1", "A.Example", 22), Verdict::Known, "groß und klein ist egal");
        assert_eq!(ok("a.example", "a.example", 2222), Verdict::Unknown, "anderer Port, anderer Eintrag");
        assert_eq!(ok("[a.example]:2222", "a.example", 2222), Verdict::Known);
        assert_eq!(ok("[a.example]:2222", "a.example", 22), Verdict::Unknown);
        assert_eq!(ok("*.example", "b.example", 22), Verdict::Known);
        assert_eq!(ok("*.example,!b.example", "b.example", 22), Verdict::Unknown);
        assert_eq!(ok("@cert-authority a.example", "a.example", 22), Verdict::Unknown);
        let salt = [7u8; 20];
        let tag = ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &salt), b"a.example");
        let hashed = format!("|1|{}|{}", Base64::encode_string(&salt), Base64::encode_string(tag.as_ref()));
        assert_eq!(ok(&hashed, "a.example", 22), Verdict::Known);
        assert_eq!(ok(&hashed, "b.example", 22), Verdict::Unknown);
    }

    #[test]
    fn check_tells_changed_revoked_and_other_type() {
        let s = seen("srv", 22, "wegwerf.pub");
        let (e, r) = (key("wegwerf.pub"), key("wegwerf-rsa.pub"));
        assert_eq!(check("", &s), Verdict::Unknown);
        assert_eq!(check(&format!("srv {}\n", other()), &s), Verdict::Changed);
        assert_eq!(check(&format!("srv {}\nsrv {e}\n", other()), &s), Verdict::Known, "eine passende Zeile genügt");
        assert_eq!(check(&format!("srv {r}\n"), &s), Verdict::Changed, "auch eine andere Art warnt, sonst ließe sich die Warnung umgehen");
        assert_eq!(check(&format!("srv {e}\n@revoked * {e}\n"), &s), Verdict::Revoked);
        assert_eq!(check("srv kaputt\nsrv\n", &s), Verdict::Unknown);
    }

    #[test]
    fn learn_creates_appends_and_replaces() {
        let fs = MemFs::with_dir(path().parent().unwrap());
        let text = |fs: &MemFs| String::from_utf8(fs.get(&path()).unwrap()).unwrap();
        let s = seen("Srv", 2222, "wegwerf.pub");
        learn(&fs, &path(), &s).unwrap();
        assert_eq!(text(&fs), format!("[srv]:2222 {}\n", key("wegwerf.pub")));
        learn(&fs, &path(), &s).unwrap();
        assert_eq!(text(&fs).lines().count(), 1, "schon bekannt");
        assert!(fs.get(&path().with_file_name("known_hosts.old")).is_none());

        let (o, e, r) = (other(), key("wegwerf.pub"), key("wegwerf-rsa.pub"));
        let old = format!("srv,10.0.0.1 {o}\nsrv {r}\n*.lan {o}\nsrv {o}");
        fs.put(&path(), old.as_bytes(), SystemTime::UNIX_EPOCH);
        let s = seen("srv", 22, "wegwerf.pub");
        learn(&fs, &path(), &s).unwrap();
        assert_eq!(text(&fs), format!("10.0.0.1 {o}\nsrv {r}\n*.lan {o}\nsrv {e}\n"));
        let before = HostKey { key: o.clone(), ..s.clone() };
        assert_eq!(check(&text(&fs), &before), Verdict::Changed, "der alte Schlüssel gilt nicht mehr");
        assert_eq!(fs.get(&path().with_file_name("known_hosts.old")).unwrap(), old.as_bytes());
    }

    #[test]
    fn parses_plain_hashed_port_and_marker() {
        let list = parse_known_hosts(&sample("\n"));
        let rows: Vec<(usize, &str, Option<&str>, &str)> = list.iter().map(|k| (k.line_no, k.hosts.as_str(), k.marker.as_deref(), k.algorithm.as_str())).collect();
        assert_eq!(
            rows,
            [(1, "a.example,10.0.0.1", None, "ED25519"), (3, "hashed", None, "RSA 2048"), (4, "[srv]:2222", None, "ED25519"), (5, "*", Some("@revoked"), "RSA 2048"), (6, "kaputt", None, "unknown")]
        );
        assert_eq!(list[0].sha256, "SHA256:KJHBhvx1K+ynB7WTtHqHsrfgovqVxF0TijDJPNgv7dM");
        assert_eq!(list[4].sha256, "");
        assert_eq!(parse_known_hosts(&sample("\r\n")).len(), 5);
    }

    #[test]
    fn remove_keeps_other_lines_and_writes_old() {
        let fs = MemFs::with_dir(path().parent().unwrap());
        let old = sample("\r\n");
        fs.put(&path(), old.as_bytes(), SystemTime::UNIX_EPOCH);
        let entry = parse_known_hosts(&old).into_iter().find(|k| k.hosts == "hashed").unwrap();
        remove_entry(&fs, &path(), &entry).unwrap();
        let new = String::from_utf8(fs.get(&path()).unwrap()).unwrap();
        assert_eq!(new, old.replace(&format!("{}\r\n", entry.raw), ""));
        assert!(!new.replace("\r\n", "").contains('\n'), "CRLF bleibt CRLF");
        assert_eq!(fs.get(&path().with_file_name("known_hosts.old")).unwrap(), old.as_bytes());
    }

    #[test]
    fn remove_refuses_changed_file_and_markers() {
        let fs = MemFs::with_dir(path().parent().unwrap());
        let old = sample("\n");
        fs.put(&path(), old.as_bytes(), SystemTime::UNIX_EPOCH);
        let list = parse_known_hosts(&old);
        let revoked = list.iter().find(|k| k.marker.is_some()).unwrap();
        assert!(remove_entry(&fs, &path(), revoked).is_err());
        fs.put(&path(), format!("neu.example {}\n{old}", key("wegwerf.pub")).as_bytes(), SystemTime::UNIX_EPOCH);
        let err = remove_entry(&fs, &path(), &list[0]).unwrap_err();
        assert!(err.contains("has changed"), "{err}");
        assert!(fs.get(&path().with_file_name("known_hosts.old")).is_none());
    }

    #[test]
    fn first_line_after_bom_can_be_removed() {
        let fs = MemFs::with_dir(path().parent().unwrap());
        let old = format!("\u{feff}x.example {}\ny.example {}\n", key("wegwerf.pub"), key("wegwerf.pub"));
        fs.put(&path(), old.as_bytes(), SystemTime::UNIX_EPOCH);
        let first = parse_known_hosts(&old).remove(0);
        remove_entry(&fs, &path(), &first).unwrap();
        assert!(String::from_utf8(fs.get(&path()).unwrap()).unwrap().starts_with("y.example"));
    }
}
