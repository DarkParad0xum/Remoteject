//! OpenSSH-Schlüsseldateien: erzeugen, lesen, schreiben und beschreiben.

use ssh_key::private::{Ed25519Keypair, KeypairData, RsaKeypair};
use ssh_key::{Algorithm, HashAlg, LineEnding, PrivateKey, PublicKey};
use zeroize::Zeroizing;

/// Welche Art Schlüssel erzeugt wird. Die Oberfläche bietet ED25519 und RSA 4096 an.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyType {
    Ed25519,
    Rsa { bits: usize },
}

/// Warum sich ein privater Schlüssel nicht öffnen lässt
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OpenError {
    NeedPassphrase,
    WrongPassphrase,
    Unsupported(String),
}

/// Was sich ohne Passwort über eine private Schlüsseldatei sagen lässt
#[derive(Clone, Debug)]
pub struct Described {
    pub algorithm: String,
    pub encrypted: bool,
    pub public: Option<PublicKey>,
}

/// Neuer Schlüssel mit Kommentar, unverschlüsselt im Speicher.
pub fn generate(kind: KeyType, comment: &str) -> Result<PrivateKey, String> {
    let mut rng = super::rng();
    let data = match kind {
        KeyType::Ed25519 => KeypairData::from(Ed25519Keypair::random(&mut rng)),
        KeyType::Rsa { bits } => KeypairData::from(RsaKeypair::random(&mut rng, bits).map_err(|e| format!("RSA-Schlüssel nicht erzeugt: {e}"))?),
    };
    PrivateKey::new(data, comment).map_err(|e| format!("Schlüssel nicht erzeugt: {e}"))
}

/// Private Datei (LF) und `.pub`-Zeile mit Zeilenende. `key` ist unverschlüsselt, mit `pass` wird
/// die Datei verschlüsselt (aes256-ctr, bcrypt wie bei ssh-keygen). Ein leeres Passwort zählt als keins.
pub fn encode(key: &PrivateKey, pass: Option<&str>) -> Result<(Zeroizing<String>, String), String> {
    let fail = |e: ssh_key::Error| format!("Schlüssel nicht geschrieben: {e}");
    let private = match pass.filter(|p| !p.is_empty()) {
        Some(p) => key.encrypt(&mut super::rng(), p).map_err(fail)?.to_openssh(LineEnding::LF).map_err(fail)?,
        None => key.to_openssh(LineEnding::LF).map_err(fail)?,
    };
    let public = key.public_key().to_openssh().map_err(fail)?;
    Ok((private, format!("{public}\n")))
}

/// BOM und CR weg, damit Dateien aus Windows-Editoren wie LF gelesen werden
fn clean(text: &str) -> Zeroizing<String> {
    Zeroizing::new(text.trim_start_matches('\u{feff}').replace('\r', ""))
}

const PEM_RSA: &str = "-----BEGIN RSA PRIVATE KEY-----";

/// Altes PEM-Format? Beim Bearbeiten wird daraus eine Datei im OpenSSH-Format.
pub fn is_pem(text: &str) -> bool {
    text.contains(PEM_RSA)
}

fn pem_encrypted(text: &str) -> bool {
    text.contains("Proc-Type: 4,ENCRYPTED") || text.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----")
}

/// Unverschlüsseltes PEM-RSA (PKCS#1) als Schlüssel ohne Kommentar
fn open_pem_rsa(text: &str) -> Result<PrivateKey, OpenError> {
    use rsa_010::pkcs1::DecodeRsaPrivateKey;
    let raw = rsa_010::PrivateKey::from_pkcs1_pem(text).map_err(|e| OpenError::Unsupported(format!("PEM nicht lesbar: {e}")))?;
    let pair = RsaKeypair::try_from(raw).map_err(|e| OpenError::Unsupported(format!("PEM nicht lesbar: {e}")))?;
    PrivateKey::new(KeypairData::from(pair), "").map_err(|e| OpenError::Unsupported(e.to_string()))
}

/// Öffnet einen privaten Schlüssel, Ergebnis immer entschlüsselt. Bei unverschlüsselten Dateien
/// wird `pass` ignoriert.
pub fn open(text: &str, pass: Option<&str>) -> Result<PrivateKey, OpenError> {
    let text = clean(text);
    if text.contains(PEM_RSA) {
        if pem_encrypted(&text) {
            return Err(OpenError::Unsupported("verschlüsseltes PEM wird nicht unterstützt".into()));
        }
        return open_pem_rsa(&text);
    }
    let key = PrivateKey::from_openssh(text.as_bytes()).map_err(|e| OpenError::Unsupported(format!("kein lesbarer Schlüssel: {e}")))?;
    if !key.is_encrypted() {
        return Ok(key);
    }
    match pass {
        None => Err(OpenError::NeedPassphrase),
        Some(p) => key.decrypt(p).map_err(|_| OpenError::WrongPassphrase),
    }
}

/// Typ, Verschlüsselung und öffentlicher Teil, ohne Passwort. `None`: kein privater Schlüssel.
pub fn describe(text: &str) -> Option<Described> {
    let text = clean(text);
    if text.contains("-----BEGIN OPENSSH PRIVATE KEY-----") {
        let key = PrivateKey::from_openssh(text.as_bytes()).ok()?;
        let public = key.public_key().clone();
        return Some(Described { algorithm: algorithm_label(&public), encrypted: key.is_encrypted(), public: Some(public) });
    }
    let kind = [(PEM_RSA, "RSA"), ("-----BEGIN EC PRIVATE KEY-----", "ECDSA"), ("-----BEGIN DSA PRIVATE KEY-----", "DSA"), ("-----BEGIN PRIVATE KEY-----", "PKCS#8"), ("-----BEGIN ENCRYPTED PRIVATE KEY-----", "PKCS#8")]
        .into_iter()
        .find(|(head, _)| text.contains(head))?
        .1;
    let encrypted = pem_encrypted(&text);
    if kind == "RSA" && !encrypted {
        if let Ok(key) = open_pem_rsa(&text) {
            let public = key.public_key().clone();
            return Some(Described { algorithm: algorithm_label(&public), encrypted, public: Some(public) });
        }
    }
    Some(Described { algorithm: kind.to_string(), encrypted, public: None })
}

/// Typ für die Tabelle: "ED25519", "RSA 4096", "ECDSA 256", "ED25519-SK", "ECDSA-SK"
pub fn algorithm_label(k: &PublicKey) -> String {
    match k.algorithm() {
        Algorithm::Ed25519 => "ED25519".into(),
        Algorithm::Rsa { .. } => match k.key_data().rsa() {
            Some(r) => format!("RSA {}", r.key_size()),
            None => "RSA".into(),
        },
        Algorithm::Ecdsa { curve } => format!("ECDSA {}", curve.as_str().trim_start_matches("nistp")),
        Algorithm::SkEd25519 => "ED25519-SK".into(),
        Algorithm::SkEcdsaSha2NistP256 => "ECDSA-SK".into(),
        other => other.as_str().to_uppercase(),
    }
}

/// Fingerabdruck wie bei `ssh-keygen -lf`: "SHA256:..."
pub fn sha256(k: &PublicKey) -> String {
    k.fingerprint(HashAlg::Sha256).to_string()
}

/// Zeile für `authorized_keys`: Typ, Base64, Kommentar, ohne Zeilenende
pub fn authorized_line(k: &PublicKey) -> String {
    k.to_openssh().unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Testdaten aus `src/sshkeys/testdata` (Wegwerfschlüssel, byte-gleich aus ssh-keygen)
    pub(crate) fn testdata(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sshkeys/testdata").join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    const UMLAUT: &str = "Jörg Müller@PC";

    #[test]
    fn random_ed25519_key_survives_encrypt_and_decrypt() {
        let key = ssh_key::PrivateKey::random(&mut crate::sshkeys::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        let locked = key.encrypt(&mut crate::sshkeys::rng(), "geheim").unwrap();
        assert!(locked.is_encrypted());
        assert_eq!(locked.decrypt("geheim").unwrap().public_key(), key.public_key());
    }

    #[test]
    fn encode_then_open_keeps_key_and_comment() {
        let key = generate(KeyType::Ed25519, UMLAUT).unwrap();
        for pass in [None, Some("test123")] {
            let (private, public) = encode(&key, pass).unwrap();
            assert!(private.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----\n"), "{pass:?}");
            assert!(!private.contains('\r'));
            assert!(public.ends_with(&format!(" {UMLAUT}\n")), "{public}");
            let back = open(&private, pass).unwrap();
            assert!(!back.is_encrypted());
            assert_eq!(back.public_key().key_data(), key.public_key().key_data());
            assert_eq!(back.comment().as_str_lossy(), UMLAUT);
            assert_eq!(describe(&private).unwrap().encrypted, pass.is_some());
        }
    }

    #[test]
    fn open_reports_need_and_wrong_passphrase() {
        let key = generate(KeyType::Ed25519, "x").unwrap();
        let (private, _) = encode(&key, Some("test123")).unwrap();
        assert_eq!(open(&private, None).unwrap_err(), OpenError::NeedPassphrase);
        assert_eq!(open(&private, Some("falsch")).unwrap_err(), OpenError::WrongPassphrase);
        assert!(open(&testdata("wegwerf"), Some("egal")).is_ok(), "unverschlüsselt: Passwort wird ignoriert");
    }

    #[test]
    fn describe_reads_type_without_passphrase() {
        let key = generate(KeyType::Ed25519, "x").unwrap();
        let (private, _) = encode(&key, Some("test123")).unwrap();
        let d = describe(&private).unwrap();
        assert_eq!(d.algorithm, "ED25519");
        assert!(d.encrypted);
        assert_eq!(d.public.unwrap().key_data(), key.public_key().key_data());
        let rsa = describe(&testdata("wegwerf-rsa")).unwrap();
        assert_eq!((rsa.algorithm.as_str(), rsa.encrypted), ("RSA 2048", false));
    }

    #[test]
    fn describe_rejects_public_and_garbage() {
        assert!(describe(&testdata("wegwerf.pub")).is_none());
        assert!(describe("hallo").is_none());
        assert!(describe("").is_none());
    }

    #[test]
    fn rsa_label_has_bits() {
        let key = generate(KeyType::Rsa { bits: 1024 }, "r").unwrap();
        assert_eq!(algorithm_label(key.public_key()), "RSA 1024");
    }

    #[test]
    fn pem_rsa_opens_and_converts() {
        use rsa_010::pkcs1::EncodeRsaPrivateKey;
        let raw = rsa_010::PrivateKey::new(&mut crate::sshkeys::rng(), 1024).unwrap();
        let pem = raw.to_pkcs1_pem(rsa_010::pkcs1::LineEnding::CRLF).unwrap();
        let d = describe(&pem).unwrap();
        assert_eq!((d.algorithm.as_str(), d.encrypted), ("RSA 1024", false));
        let key = open(&pem, None).unwrap();
        assert_eq!(Some(key.public_key().key_data()), d.public.as_ref().map(|p| p.key_data()));
        let (private, _) = encode(&key, None).unwrap();
        assert!(private.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"));
        let locked = "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00\n\nAAAA\n-----END RSA PRIVATE KEY-----\n";
        let d = describe(locked).unwrap();
        assert!(d.encrypted && d.public.is_none(), "{d:?}");
        assert!(matches!(open(locked, Some("x")), Err(OpenError::Unsupported(_))));
    }

    #[test]
    fn sha256_and_line_match_ssh_keygen() {
        let line = testdata("wegwerf.pub");
        let public = PublicKey::from_openssh(&line).unwrap();
        assert_eq!(sha256(&public), "SHA256:KJHBhvx1K+ynB7WTtHqHsrfgovqVxF0TijDJPNgv7dM");
        assert_eq!(authorized_line(&public), line.trim_end());
        let rsa = describe(&testdata("wegwerf-rsa")).unwrap().public.unwrap();
        assert_eq!(sha256(&rsa), "SHA256:yKfGfnLItTrPN+/+oHxos+3Y0uRmC0+QnkKQQAShsJY");
    }
}
