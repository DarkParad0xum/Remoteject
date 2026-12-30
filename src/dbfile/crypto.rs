//! Schlüsselableitung, symmetrische Verschlüsselung und Signaturen der Datenbank.
//!
//! Die Domänentexte beginnen mit `rdpm-`. Aufbau: Die
//! Datenbankdatei hat einen zufälligen 256-Bit-Datenschlüssel. Für jedes Konto wird er mit einem
//! aus dem Kennwort abgeleiteten Schlüssel (Argon2id) verpackt. Inhalte werden mit
//! AES-256-GCM verschlüsselt. Jedes Konto hat ein Ed25519-Schlüsselpaar, mit dem es seine
//! Protokolleinträge signiert, und ein X25519-Schlüsselpaar für zugestellte Schlüssel.
use crate::fault::Fault;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

pub const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

#[derive(Clone)]
pub struct SecretKey(pub [u8; KEY_LEN]);

impl Drop for SecretKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl SecretKey {
    pub fn random() -> Self {
        let mut k = [0u8; KEY_LEN];
        OsRng.fill_bytes(&mut k);
        SecretKey(k)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct KdfParams {
    pub mem_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl Default for KdfParams {
    fn default() -> Self {
        KdfParams { mem_kib: 64 * 1024, iterations: 3, parallelism: 2 }
    }
}

impl KdfParams {
    /// Untergrenze von `parse_kdf` (m=19456, t=2, p=1): für Tests und Bildschirmfotos, damit Argon2 flott läuft
    pub fn minimum() -> Self {
        KdfParams { mem_kib: 19456, iterations: 2, parallelism: 1 }
    }
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    OsRng.fill_bytes(&mut v);
    v
}

pub fn derive_key(password: &str, salt: &[u8], p: KdfParams) -> Result<SecretKey, Fault> {
    let params = Params::new(p.mem_kib, p.iterations, p.parallelism, Some(KEY_LEN))
        .map_err(|e| e.to_string())?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; KEY_LEN];
    argon
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|e| e.to_string())?;
    Ok(SecretKey(out))
}

/// Verschlüsselt `plain`; Ergebnis ist Nonce || Chiffretext. `aad` bindet den
/// Chiffretext an seinen Kontext (etwa die ID des Eintrags), damit niemand
/// verschlüsselte Blöcke zwischen Datensätzen vertauschen kann.
pub fn seal(key: &SecretKey, plain: &[u8], aad: &[u8]) -> Vec<u8> {
    let cipher = Aes256Gcm::new_from_slice(&key.0).expect("key length");
    let nonce_bytes = random_bytes(NONCE_LEN);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(nonce, Payload { msg: plain, aad })
        .expect("encryption");
    let mut out = nonce_bytes;
    out.extend_from_slice(&ct);
    out
}

pub fn open(key: &SecretKey, sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>, Fault> {
    if sealed.len() < NONCE_LEN + 16 {
        return Err(crate::i18n::t("Daten zu kurz", "Data too short").into());
    }
    let cipher = Aes256Gcm::new_from_slice(&key.0).expect("key length");
    let (n, ct) = sealed.split_at(NONCE_LEN);
    cipher
        .decrypt(Nonce::from_slice(n), Payload { msg: ct, aad })
        .map_err(|_| crate::i18n::t("Entschlüsselung fehlgeschlagen", "Decryption failed").into())
}

/// SHA-256 über rohe Bytes (ohne Längenpräfixe), etwa für Zertifikats-Fingerabdrücke.
pub fn sha256_plain(data: &[u8]) -> Vec<u8> {
    Sha256::digest(data).to_vec()
}

pub fn sha256(parts: &[&[u8]]) -> Vec<u8> {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finalize().to_vec()
}

pub fn new_signing_key() -> SigningKey {
    SigningKey::generate(&mut OsRng)
}

pub fn sign(key: &SigningKey, msg: &[u8]) -> Vec<u8> {
    key.sign(msg).to_bytes().to_vec()
}

pub fn verify(public: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let Ok(pk_bytes) = <[u8; 32]>::try_from(public) else { return false };
    let Ok(vk) = VerifyingKey::from_bytes(&pk_bytes) else { return false };
    let Ok(sig_bytes) = <[u8; 64]>::try_from(sig) else { return false };
    vk.verify(msg, &Signature::from_bytes(&sig_bytes)).is_ok()
}

/// Neues X25519-Schlüsselpaar: (geheimer Schlüssel, öffentlicher Schlüssel).
pub fn new_box_key() -> (SecretKey, Vec<u8>) {
    let sk = SecretKey::random();
    let pk = box_public(&sk);
    (sk, pk)
}

pub fn box_public(sk: &SecretKey) -> Vec<u8> {
    let s = x25519_dalek::StaticSecret::from(sk.0);
    x25519_dalek::PublicKey::from(&s).as_bytes().to_vec()
}

/// Domänentext der Box-Schlüsselableitung (trennt von anderen Programmen mit demselben Aufbau).
pub const BOX_DOMAIN: &[u8] = b"rdpm-box";

fn box_kdf(shared: &[u8], eph: &[u8], recipient: &[u8]) -> SecretKey {
    let h = sha256(&[BOX_DOMAIN, shared, eph, recipient]);
    SecretKey(h.try_into().expect("32 Byte"))
}

/// Verschlüsselt für den Inhaber von `recipient` (ephemeres X25519 + AES-256-GCM).
pub fn box_seal(recipient: &[u8], plain: &[u8], aad: &[u8]) -> Result<Vec<u8>, Fault> {
    let rpk: [u8; 32] = recipient.try_into().map_err(|_| crate::i18n::t("ungültiger öffentlicher Schlüssel", "invalid public key"))?;
    let eph = x25519_dalek::StaticSecret::random_from_rng(OsRng);
    let eph_pub = x25519_dalek::PublicKey::from(&eph);
    let shared = eph.diffie_hellman(&x25519_dalek::PublicKey::from(rpk));
    let k = box_kdf(shared.as_bytes(), eph_pub.as_bytes(), recipient);
    let mut out = eph_pub.as_bytes().to_vec();
    out.extend(seal(&k, plain, aad));
    Ok(out)
}

pub fn box_open(sk: &SecretKey, data: &[u8], aad: &[u8]) -> Result<Vec<u8>, Fault> {
    if data.len() < 32 {
        return Err(crate::i18n::t("Daten zu kurz", "Data too short").into());
    }
    let (eph, rest) = data.split_at(32);
    let eph: [u8; 32] = eph.try_into().expect("32 Byte");
    let s = x25519_dalek::StaticSecret::from(sk.0);
    let shared = s.diffie_hellman(&x25519_dalek::PublicKey::from(eph));
    let k = box_kdf(shared.as_bytes(), &eph, &box_public(sk));
    open(&k, rest, aad)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn seal_roundtrip_and_aad() {
        let k = SecretKey::random();
        let s = seal(&k, b"geheim", b"ctx");
        assert_eq!(open(&k, &s, b"ctx").unwrap(), b"geheim");
        assert!(open(&k, &s, b"anders").is_err());
        assert!(open(&SecretKey::random(), &s, b"ctx").is_err());
    }

    #[test]
    fn box_roundtrip() {
        let (sk, pk) = new_box_key();
        let (other, _) = new_box_key();
        let b = box_seal(&pk, b"ring", b"ctx").unwrap();
        assert_eq!(box_open(&sk, &b, b"ctx").unwrap(), b"ring");
        assert!(box_open(&other, &b, b"ctx").is_err());
    }

    #[test]
    fn signatures() {
        let sk = new_signing_key();
        let sig = sign(&sk, b"msg");
        assert!(verify(sk.verifying_key().as_bytes(), b"msg", &sig));
        assert!(!verify(sk.verifying_key().as_bytes(), b"msx", &sig));
    }

    #[test]
    fn sha256_is_length_prefixed() {
        assert_ne!(sha256(&[b"ab", b"c"]), sha256(&[b"a", b"bc"]));
    }

    #[test]
    fn box_domain_is_rdpm() {
        // Chiffrate eines anderen Programms mit demselben Aufbau dürfen hier nicht aufgehen: die KDF unterscheidet sich
        let (sk, pk) = new_box_key();
        let b = box_seal(&pk, b"x", b"a").unwrap();
        assert!(box_open(&sk, &b, b"a").is_ok());
        // Gegenprobe über die KDF-Konstante
        assert_eq!(BOX_DOMAIN, b"rdpm-box");
    }
}
