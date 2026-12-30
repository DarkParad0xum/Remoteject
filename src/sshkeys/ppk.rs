//! PuTTY-Schlüsseldatei, Format 3 ("PuTTY-User-Key-File-3"), nach der PuTTY-Doku Anhang C.
//! Geschrieben wird nur; gelesen werden nur die Kopfzeilen für die Tabelle.

use hmac_013::{Hmac, KeyInit, Mac};
use sha2_011::Sha256;
use ssh_key::PrivateKey;
use ssh_key::encoding::base64::{Base64, Encoding};
use ssh_key::encoding::Encode;
use ssh_key::private::KeypairData;
use zeroize::Zeroizing;

/// Kopfzeilen einer `.ppk`
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PpkHeader {
    pub algorithm: String,
    pub encrypted: bool,
    pub comment: String,
}

/// Argon2-Werte für verschlüsselte Dateien (Spec: fest, PuTTYgen misst sonst auf etwa 100 ms ein)
const ARGON2_MEMORY: u32 = 8192;
const ARGON2_PASSES: u32 = 21;
const ARGON2_PARALLELISM: u32 = 1;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Base64 in Zeilen zu 64 Zeichen
fn base64_lines(bytes: &[u8]) -> Vec<String> {
    let text = Base64::encode_string(bytes);
    text.as_bytes().chunks(64).map(|c| String::from_utf8_lossy(c).into_owned()).collect()
}

/// Privater Teil im PuTTY-Format: ED25519 ein String mit 32 Byte, RSA d, p, q, iqmp als mpint
fn private_blob(key: &PrivateKey) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut out = Zeroizing::new(Vec::new());
    let fail = |e: ssh_key::encoding::Error| format!("PuTTY-Datei nicht geschrieben: {e}");
    match key.key_data() {
        KeypairData::Ed25519(pair) => pair.private.to_bytes().as_slice().encode(&mut *out).map_err(fail)?,
        KeypairData::Rsa(pair) => {
            let p = pair.private();
            for m in [p.d(), p.p(), p.q(), p.iqmp()] {
                m.encode(&mut *out).map_err(fail)?;
            }
        }
        _ => return Err(format!("PuTTY-Datei für {} wird nicht unterstützt", key.algorithm())),
    }
    Ok(out)
}

/// PPK 3 aus einem entschlüsselten Schlüssel. Mit `pass` (nicht leer) verschlüsselt mit Argon2id
/// und AES-256-CBC, `salt` gilt nur dann. `eol` trennt die Zeilen und steht auch am Ende.
pub fn write_ppk(key: &PrivateKey, pass: Option<&str>, salt: [u8; 16], eol: &str) -> Result<Zeroizing<String>, String> {
    if key.is_encrypted() {
        return Err("Schlüssel ist noch verschlüsselt".into());
    }
    let pass = pass.filter(|p| !p.is_empty());
    let algo = key.algorithm().as_str().to_string();
    let comment = key.comment().as_str_lossy().to_string();
    let public = key.public_key().key_data().encode_vec().map_err(|e| format!("PuTTY-Datei nicht geschrieben: {e}"))?;
    let mut private = private_blob(key)?;
    let encryption = if pass.is_some() { "aes256-cbc" } else { "none" };

    // Argon2 liefert 80 Byte: AES-Schlüssel, IV, MAC-Schlüssel. Ohne Passwort ist der MAC-Schlüssel leer.
    let mut derived = Zeroizing::new([0u8; 80]);
    if let Some(p) = pass {
        let params = argon2_06::Params::new(ARGON2_MEMORY, ARGON2_PASSES, ARGON2_PARALLELISM, Some(80)).map_err(|e| e.to_string())?;
        argon2_06::Argon2::new(argon2_06::Algorithm::Argon2id, argon2_06::Version::V0x13, params)
            .hash_password_into(p.as_bytes(), &salt, &mut *derived)
            .map_err(|e| format!("Passwort nicht verarbeitet: {e}"))?;
        // Auffüllen auf ganze AES-Blöcke, mit Zufall wie PuTTYgen
        let pad = (16 - private.len() % 16) % 16;
        let mut fill = vec![0u8; pad];
        rand_core_010::Rng::fill_bytes(&mut super::rng(), &mut fill);
        private.extend_from_slice(&fill);
    }
    let mac_key: &[u8] = if pass.is_some() { &derived[48..80] } else { &[] };

    let mut mac_input = Zeroizing::new(Vec::new());
    for field in [algo.as_bytes(), encryption.as_bytes(), comment.as_bytes(), &public, &private] {
        field.encode(&mut *mac_input).map_err(|e| format!("PuTTY-Datei nicht geschrieben: {e}"))?;
    }
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(mac_key).map_err(|e| e.to_string())?;
    mac.update(&mac_input);
    let mac = mac.finalize().into_bytes();

    if pass.is_some() {
        ssh_key::Cipher::Aes256Cbc
            .encrypt(&derived[..32], &derived[32..48], &mut private)
            .map_err(|e| format!("PuTTY-Datei nicht verschlüsselt: {e}"))?;
    }

    let public_lines = base64_lines(&public);
    let private_lines = base64_lines(&private);
    let mut lines = vec![format!("PuTTY-User-Key-File-3: {algo}"), format!("Encryption: {encryption}"), format!("Comment: {comment}"), format!("Public-Lines: {}", public_lines.len())];
    lines.extend(public_lines);
    if pass.is_some() {
        lines.extend([
            "Key-Derivation: Argon2id".to_string(),
            format!("Argon2-Memory: {ARGON2_MEMORY}"),
            format!("Argon2-Passes: {ARGON2_PASSES}"),
            format!("Argon2-Parallelism: {ARGON2_PARALLELISM}"),
            format!("Argon2-Salt: {}", hex(&salt)),
        ]);
    }
    lines.push(format!("Private-Lines: {}", private_lines.len()));
    lines.extend(private_lines);
    lines.push(format!("Private-MAC: {}", hex(&mac)));
    let mut out = Zeroizing::new(String::new());
    for l in &lines {
        out.push_str(l);
        out.push_str(eol);
    }
    Ok(out)
}

/// Typ für die Tabelle aus dem Algorithmusnamen der Datei
fn label(algo: &str) -> String {
    match algo {
        "ssh-ed25519" => "ED25519".into(),
        "ssh-rsa" => "RSA".into(),
        "ecdsa-sha2-nistp256" => "ECDSA 256".into(),
        "ecdsa-sha2-nistp384" => "ECDSA 384".into(),
        "ecdsa-sha2-nistp521" => "ECDSA 521".into(),
        other => other.to_uppercase(),
    }
}

/// Nur die Kopfzeilen: Version 2 oder 3, Algorithmus, Verschlüsselung, Kommentar
pub fn ppk_header(text: &str) -> Option<PpkHeader> {
    let mut lines = text.trim_start_matches('\u{feff}').lines().map(|l| l.trim_end_matches('\r'));
    let (head, algo) = lines.next()?.split_once(": ")?;
    if head != "PuTTY-User-Key-File-2" && head != "PuTTY-User-Key-File-3" {
        return None;
    }
    let (mut encrypted, mut comment) = (false, String::new());
    for l in lines.take(4) {
        match l.split_once(": ") {
            Some(("Encryption", v)) => encrypted = v != "none",
            Some(("Comment", v)) => comment = v.to_string(),
            _ => {}
        }
    }
    Some(PpkHeader { algorithm: label(algo), encrypted, comment })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sshkeys::openssh::tests::testdata;
    use crate::sshkeys::openssh::{self, KeyType};

    const SALT: [u8; 16] = [7; 16];

    fn keys() -> Vec<PrivateKey> {
        vec![openssh::generate(KeyType::Ed25519, "e").unwrap(), openssh::generate(KeyType::Rsa { bits: 1024 }, "r").unwrap()]
    }

    fn same(a: &PrivateKey, b: &PrivateKey) -> bool {
        a.key_data() == b.key_data() && a.comment() == b.comment()
    }

    #[test]
    fn ppk_without_pass_opens_in_ssh_key() {
        for k in keys() {
            let text = write_ppk(&k, None, SALT, "\n").unwrap();
            assert!(same(&PrivateKey::from_ppk(text.as_str(), None).unwrap(), &k), "{}", k.algorithm());
            assert!(text.contains("Encryption: none\n"));
        }
    }

    #[test]
    fn ppk_with_pass_opens_in_ssh_key() {
        for k in keys() {
            let text = write_ppk(&k, Some("test123"), SALT, "\n").unwrap();
            assert!(same(&PrivateKey::from_ppk(text.as_str(), Some("test123".into())).unwrap(), &k), "{}", k.algorithm());
            assert!(PrivateKey::from_ppk(text.as_str(), Some("falsch".into())).is_err());
            assert!(text.contains("Encryption: aes256-cbc\n") && text.contains("Argon2-Passes: 21\n"));
        }
    }

    #[test]
    fn ppk_keeps_comment_with_umlaut() {
        let k = openssh::generate(KeyType::Ed25519, "Jörg Müller@PC").unwrap();
        let text = write_ppk(&k, None, SALT, "\n").unwrap();
        assert!(text.contains("Comment: Jörg Müller@PC\n"));
        assert_eq!(PrivateKey::from_ppk(text.as_str(), None).unwrap().comment().as_str_lossy(), "Jörg Müller@PC");
    }

    #[test]
    fn ppk_lines_are_64_wide_and_header_order() {
        let k = openssh::generate(KeyType::Rsa { bits: 1024 }, "r").unwrap();
        let text = write_ppk(&k, Some("x"), SALT, "\r\n").unwrap();
        let keys: Vec<&str> = text.split("\r\n").filter_map(|l| l.split_once(": ").map(|(k, _)| k)).collect();
        assert_eq!(
            keys,
            ["PuTTY-User-Key-File-3", "Encryption", "Comment", "Public-Lines", "Key-Derivation", "Argon2-Memory", "Argon2-Passes", "Argon2-Parallelism", "Argon2-Salt", "Private-Lines", "Private-MAC"]
        );
        assert!(text.split("\r\n").all(|l| l.len() <= 64 || l.contains(": ")));
        assert!(text.ends_with("\r\n") && !text.replace("\r\n", "").contains('\n'));
        assert!(text.contains("Argon2-Salt: 07070707070707070707070707070707\r\n"));
    }

    #[test]
    fn ppk_header_reads_head_only() {
        let k = openssh::generate(KeyType::Ed25519, "kopf").unwrap();
        let plain = write_ppk(&k, None, SALT, "\n").unwrap();
        assert_eq!(ppk_header(&plain), Some(PpkHeader { algorithm: "ED25519".into(), encrypted: false, comment: "kopf".into() }));
        let locked = write_ppk(&k, Some("x"), SALT, "\r\n").unwrap();
        assert!(ppk_header(&locked).unwrap().encrypted);
        let v2 = "PuTTY-User-Key-File-2: ssh-rsa\r\nEncryption: aes256-cbc\r\nComment: alt\r\n";
        assert_eq!(ppk_header(v2), Some(PpkHeader { algorithm: "RSA".into(), encrypted: true, comment: "alt".into() }));
        assert_eq!(ppk_header("hallo"), None);
    }

    /// Feste Testdaten aus PuTTYgen 0.85, falls vorhanden
    fn probe(name: &str) -> Option<String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sshkeys/testdata").join(name);
        if !path.exists() {
            eprintln!("{name} fehlt, Vergleich mit PuTTYgen übersprungen");
            return None;
        }
        Some(testdata(name))
    }

    #[test]
    fn ppk_matches_puttygen_without_pass() {
        for name in ["wegwerf", "wegwerf-rsa"] {
            let Some(sample) = probe(&format!("{name}-ohne.ppk")) else { continue };
            let eol = if sample.contains("\r\n") { "\r\n" } else { "\n" };
            let key = openssh::open(&testdata(name), None).unwrap();
            assert_eq!(write_ppk(&key, None, SALT, eol).unwrap().as_str(), sample, "{name}");
        }
    }

    #[test]
    fn puttygen_ppk_with_pass_opens() {
        for name in ["wegwerf", "wegwerf-rsa"] {
            let Some(sample) = probe(&format!("{name}-mit.ppk")) else { continue };
            let key = openssh::open(&testdata(name), None).unwrap();
            assert!(same(&PrivateKey::from_ppk(sample, Some("test123".into())).unwrap(), &key), "{name}");
        }
    }
}
