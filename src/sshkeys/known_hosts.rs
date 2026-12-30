//! `known_hosts`: Einträge anzeigen und einzelne Zeilen löschen, wenn ein Server einen neuen
//! Schlüssel hat. Vorher wird die alte Datei als `known_hosts.old` gesichert, wie bei `ssh-keygen -R`.

use std::path::Path;

use ssh_key::PublicKey;
use zeroize::Zeroizing;

use super::files::{FileOp, KeyFs, apply_ops};
use super::openssh;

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
        let hosts = if first.starts_with("|1|") { "gehasht".to_string() } else { first.to_string() };
        let public = match (words.next(), words.next()) {
            (Some(kind), Some(data)) => PublicKey::from_openssh(&format!("{kind} {data}")).ok(),
            _ => None,
        };
        let (algorithm, sha256) = match &public {
            Some(k) => (openssh::algorithm_label(k), openssh::sha256(k)),
            None => ("unbekannt".to_string(), String::new()),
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
        return Err(format!("Einträge mit {} werden nicht gelöscht", entry.marker.as_deref().unwrap_or_default()));
    }
    let old = fs.read_head(path, 16 << 20).map_err(|e| format!("known_hosts nicht lesbar: {e}"))?;
    let text = String::from_utf8_lossy(&old).into_owned();
    let segments: Vec<&str> = text.split_inclusive('\n').collect();
    let same = segments.get(entry.line_no).is_some_and(|l| l.trim_start_matches('\u{feff}').trim_end_matches('\n').trim_end_matches('\r') == entry.raw);
    if !same {
        return Err("known_hosts hat sich geändert, bitte neu lesen".into());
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

    #[test]
    fn parses_plain_hashed_port_and_marker() {
        let list = parse_known_hosts(&sample("\n"));
        let rows: Vec<(usize, &str, Option<&str>, &str)> = list.iter().map(|k| (k.line_no, k.hosts.as_str(), k.marker.as_deref(), k.algorithm.as_str())).collect();
        assert_eq!(
            rows,
            [(1, "a.example,10.0.0.1", None, "ED25519"), (3, "gehasht", None, "RSA 2048"), (4, "[srv]:2222", None, "ED25519"), (5, "*", Some("@revoked"), "RSA 2048"), (6, "kaputt", None, "unbekannt")]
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
        let entry = parse_known_hosts(&old).into_iter().find(|k| k.hosts == "gehasht").unwrap();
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
        assert!(err.contains("geändert"), "{err}");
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
