//! OTP am Server: Das Programm legt das TOTP-Geheimnis eines Kontos zusätzlich für den Server
//! verschlüsselt in der Datenbank ab (Spalte `otp_server`). Der Server verlangt den Code dann
//! schon bei der Anmeldung, bevor er die Datei herausgibt.
//!
//! Domänentexte `rdpm-…`. Gegenstück im Programm:
//! `otp::server_blob` (src/otp.rs) und `box_seal` (src/dbfile/crypto.rs, `BOX_DOMAIN`). Beide
//! Seiten müssen gleich bleiben, sonst öffnet der Server kein Blob mehr; der Test
//! `formulas_match_server` in src/server/client.rs prüft das.
//!
//! `otp_server` = öffentlicher Server-Schlüssel (32) || box_seal(Klartext), Klartext =
//! Algorithmus (1: 0 = SHA1, 1 = SHA256, 2 = SHA512) || Stellen (1) || Periode (8, BE) ||
//! Geheimnis, AAD `otp-server:{user_id}`. box_seal = ephemerer X25519-Schlüssel || Nonce ||
//! AES-256-GCM, Schlüssel sha256(`rdpm-box`, geteiltes Geheimnis, ephemer, Empfänger).

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

/// Gültigkeit eines OTP-Tickets: so lange meldet sich das Programm ohne neuen Code wieder an.
pub const TICKET_SECS: u64 = 7 * 24 * 3600;

/// Wie `crypto::sha256` im Programm: jeder Teil mit vorangestellter Länge (u64, LE).
fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finalize().into()
}

/// Privater X25519-Schlüssel des Servers, abgeleitet aus server-secret.bin. Ein neues
/// server-secret.bin heißt ein neuer Schlüssel: bestehende `otp_server` passen dann nicht mehr.
pub fn box_secret(server_secret: &[u8]) -> [u8; 32] {
    sha256(&[b"rdpm-otp-box", server_secret])
}

pub fn box_public(sk: &[u8; 32]) -> [u8; 32] {
    x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(*sk)).to_bytes()
}

fn box_open(sk: &[u8; 32], data: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 32 + 12 + 16 {
        return None;
    }
    let (eph, rest) = data.split_at(32);
    let eph: [u8; 32] = eph.try_into().ok()?;
    let shared = x25519_dalek::StaticSecret::from(*sk).diffie_hellman(&x25519_dalek::PublicKey::from(eph));
    // Domäne wie `crypto::BOX_DOMAIN` im Programm
    let k = sha256(&[b"rdpm-box", shared.as_bytes(), &eph, &box_public(sk)]);
    let (n, ct) = rest.split_at(12);
    Aes256Gcm::new_from_slice(&k).ok()?.decrypt(Nonce::from_slice(n), Payload { msg: ct, aad }).ok()
}

pub struct Totp {
    algo: u8,
    digits: u32,
    period: u64,
    secret: Vec<u8>,
}

/// Ergebnis beim Lesen von `otp_server`.
pub enum Stored {
    Totp(Totp),
    /// Für einen anderen Server-Schlüssel verpackt (server-secret.bin neu): nicht prüfbar,
    /// das Programm verpackt neu bei der nächsten Anmeldung.
    OtherKey,
    /// Für diesen Server verpackt, aber nicht lesbar.
    Broken,
}

pub fn open_stored(sk: &[u8; 32], uid: &str, blob: &[u8]) -> Stored {
    if blob.len() < 32 || blob[..32] != box_public(sk) {
        return Stored::OtherKey;
    }
    let Some(p) = box_open(sk, &blob[32..], format!("otp-server:{uid}").as_bytes()) else { return Stored::Broken };
    if p.len() < 11 || p[0] > 2 || !(6..=8).contains(&p[1]) {
        return Stored::Broken;
    }
    let period = u64::from_be_bytes(p[2..10].try_into().expect("8 Byte"));
    if period == 0 {
        return Stored::Broken;
    }
    Stored::Totp(Totp { algo: p[0], digits: p[1] as u32, period, secret: p[10..].to_vec() })
}

fn hmac(algo: u8, key: &[u8], msg: &[u8]) -> Vec<u8> {
    match algo {
        0 => <Hmac<sha1::Sha1> as Mac>::new_from_slice(key).expect("hmac").chain_update(msg).finalize().into_bytes().to_vec(),
        1 => <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac").chain_update(msg).finalize().into_bytes().to_vec(),
        _ => <Hmac<sha2::Sha512> as Mac>::new_from_slice(key).expect("hmac").chain_update(msg).finalize().into_bytes().to_vec(),
    }
}

impl Totp {
    pub(crate) fn code_at_step(&self, step: u64) -> String {
        let h = hmac(self.algo, &self.secret, &step.to_be_bytes());
        let off = (h[h.len() - 1] & 0x0f) as usize;
        let bin = ((h[off] as u32 & 0x7f) << 24) | ((h[off + 1] as u32) << 16) | ((h[off + 2] as u32) << 8) | h[off + 3] as u32;
        format!("{:0w$}", bin % 10u32.pow(self.digits), w = self.digits as usize)
    }

    /// Passt der Code zu einem Zeitschritt um `now` (eine Periode davor und danach) und liegt
    /// dieser nach `used`? Liefert den Zeitschritt. Ein Code gilt so nur einmal. Verglichen wird
    /// in konstanter Zeit (`crate::same`).
    pub fn check(&self, code: &str, now: u64, used: u64) -> Option<u64> {
        let code: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
        let step = now / self.period;
        [step.saturating_sub(1), step, step + 1].into_iter().find(|&s| s > used && crate::same(&self.code_at_step(s), &code))
    }
}

fn ticket_mac(secret: &[u8], db: &str, uid: &str, exp: u64, blob: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret).expect("hmac");
    m.update(&sha256(&[b"rdpm-otp-ticket", db.as_bytes(), uid.as_bytes(), &exp.to_be_bytes(), &sha256(&[blob])]));
    m.finalize().into_bytes().to_vec()
}

/// Ticket nach gültigem Code. Gilt nur für dieses Konto und dieses OTP-Geheimnis.
pub fn ticket(secret: &[u8], db: &str, uid: &str, blob: &[u8], now: u64) -> String {
    let exp = now + TICKET_SECS;
    let mac: String = ticket_mac(secret, db, uid, exp, blob).iter().map(|b| format!("{b:02x}")).collect();
    format!("{exp}.{mac}")
}

pub fn ticket_ok(secret: &[u8], db: &str, uid: &str, blob: &[u8], now: u64, t: &str) -> bool {
    let Some((exp, mac)) = t.split_once('.') else { return false };
    let Ok(exp) = exp.parse::<u64>() else { return false };
    if exp <= now || exp > now + TICKET_SECS {
        return false;
    }
    let want: String = ticket_mac(secret, db, uid, exp, blob).iter().map(|b| format!("{b:02x}")).collect();
    crate::same(&want, mac)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn rfc6238_and_single_use() {
        let t = Totp { algo: 0, digits: 8, period: 30, secret: b"12345678901234567890".to_vec() };
        assert_eq!(t.check("94287082", 59, 0), Some(1));
        // Schon benutzt: derselbe Zeitschritt geht nicht noch einmal
        assert_eq!(t.check("94287082", 59, 1), None);
        assert_eq!(t.check("07081804", 1111111109, 0), Some(1111111109 / 30));
        assert_eq!(t.check("12345678", 59, 0), None);
    }

    #[test]
    fn tickets_are_bound() {
        let s = b"geheim";
        let t = ticket(s, "team", "u1", b"blob", 1000);
        assert!(ticket_ok(s, "team", "u1", b"blob", 1000, &t));
        assert!(!ticket_ok(s, "team", "u2", b"blob", 1000, &t));
        assert!(!ticket_ok(s, "team", "u1", b"neu", 1000, &t));
        assert!(!ticket_ok(s, "team", "u1", b"blob", 1000 + TICKET_SECS, &t));
        assert!(!ticket_ok(b"anders", "team", "u1", b"blob", 1000, &t));
    }

    /// `otp_server` wie `otp::server_blob` im Programm (src/otp.rs, `box_seal` in
    /// src/dbfile/crypto.rs), hier unabhängig nachgebaut, mit wählbarem Domänentext der Box.
    pub(crate) fn client_blob(server_pub: &[u8; 32], uid: &str, algo: u8, digits: u8, period: u64, key: &[u8], domain: &[u8]) -> Vec<u8> {
        use rand::RngCore;
        let mut plain = vec![algo, digits];
        plain.extend(period.to_be_bytes());
        plain.extend(key);
        let mut eph_sk = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut eph_sk);
        let eph = x25519_dalek::StaticSecret::from(eph_sk);
        let eph_pub = x25519_dalek::PublicKey::from(&eph);
        let shared = eph.diffie_hellman(&x25519_dalek::PublicKey::from(*server_pub));
        let k = sha256(&[domain, shared.as_bytes(), eph_pub.as_bytes(), server_pub]);
        let mut nonce = [0u8; 12];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let aad = format!("otp-server:{uid}");
        let ct = Aes256Gcm::new_from_slice(&k).unwrap().encrypt(Nonce::from_slice(&nonce), Payload { msg: &plain, aad: aad.as_bytes() }).unwrap();
        let mut out = server_pub.to_vec();
        out.extend(eph_pub.as_bytes());
        out.extend(nonce);
        out.extend(ct);
        out
    }

    /// Box mit dem Domänentext des Programms (`crypto::BOX_DOMAIN` = `rdpm-box`) geht auf, mit
    /// dem eines anderen Programms nicht; ebenso nicht für ein anderes Konto oder einen anderen Schlüssel.
    #[test]
    fn domains_are_rdpm() {
        let sk = box_secret(&[7u8; 32]);
        assert_eq!(sk, sha256(&[b"rdpm-otp-box", &[7u8; 32]]), "Server-Box-Schlüssel mit Domäne rdpm-otp-box");
        let pk = box_public(&sk);
        let blob = client_blob(&pk, "u1", 1, 8, 60, b"12345678901234567890", b"rdpm-box");
        match open_stored(&sk, "u1", &blob) {
            Stored::Totp(t) => assert_eq!((t.algo, t.digits, t.period, t.secret.as_slice()), (1, 8, 60, &b"12345678901234567890"[..])),
            _ => panic!("Blob mit rdpm-box geht nicht auf"),
        }
        assert!(matches!(open_stored(&sk, "u2", &blob), Stored::Broken), "anderes Konto");
        let fremd = client_blob(&pk, "u1", 1, 8, 60, b"12345678901234567890", b"fremd-box");
        assert!(matches!(open_stored(&sk, "u1", &fremd), Stored::Broken), "Blob mit fremd-box geht auf");
        assert!(matches!(open_stored(&box_secret(&[8u8; 32]), "u1", &blob), Stored::OtherKey));
        // Ticket-MAC mit eigener Domäne: ein fremdes Ticket gilt hier nicht
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(b"s").unwrap();
        m.update(&sha256(&[b"fremd-otp-ticket", b"team", b"u1", &(1000 + TICKET_SECS).to_be_bytes(), &sha256(&[b"blob"])]));
        let foreign: String = m.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
        assert!(!ticket_ok(b"s", "team", "u1", b"blob", 1000, &format!("{}.{foreign}", 1000 + TICKET_SECS)));
        assert!(ticket_ok(b"s", "team", "u1", b"blob", 1000, &ticket(b"s", "team", "u1", b"blob", 1000)));
    }
}
