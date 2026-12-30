//! TOTP nach RFC 6238 für Web-Anmeldungen. Das Geheimnis steht in den Anmeldedaten als Base32
//! (wie unter dem QR-Code angezeigt) oder als `otpauth://totp/...`-Link aus dem QR-Code.

use crate::i18n::{t, tf};
use hmac::{Hmac, Mac};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Algo {
    Sha1,
    Sha256,
    Sha512,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Totp {
    pub key: Vec<u8>,
    pub digits: u32,
    pub period: u64,
    pub algo: Algo,
}

impl Totp {
    /// Base32-Geheimnis oder otpauth-Link lesen. Leerzeichen, Bindestriche und Padding sind egal, im
    /// Link auch Groß und Klein vor dem Geheimnis; seine Werte dürfen prozentkodiert sein.
    pub fn parse(input: &str) -> Result<Totp, String> {
        const SCHEME: &str = "otpauth://";
        let input = input.trim();
        if input.is_empty() {
            return Err(t("leer", "empty").into());
        }
        let mut totp = Totp { key: Vec::new(), digits: 6, period: 30, algo: Algo::Sha1 };
        let link = input.get(..SCHEME.len()).filter(|s| s.eq_ignore_ascii_case(SCHEME)).map(|_| &input[SCHEME.len()..]);
        let secret = if let Some(rest) = link {
            if !rest.to_ascii_lowercase().starts_with("totp/") {
                return Err(t("nur TOTP-Links (otpauth://totp/...)", "only TOTP links (otpauth://totp/...)").into());
            }
            let query = rest.split_once('?').map(|(_, q)| q).unwrap_or("");
            let mut secret = None;
            for pair in query.split('&') {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                let v = percent_decode(v);
                match k.to_ascii_lowercase().as_str() {
                    "secret" => secret = Some(v),
                    "digits" => totp.digits = v.parse().map_err(|_| t("digits ungültig", "digits invalid"))?,
                    "period" => totp.period = v.parse().map_err(|_| t("period ungültig", "period invalid"))?,
                    "algorithm" => {
                        totp.algo = match v.to_ascii_uppercase().as_str() {
                            "SHA1" => Algo::Sha1,
                            "SHA256" => Algo::Sha256,
                            "SHA512" => Algo::Sha512,
                            _ => return Err(tf("Algorithmus {} unbekannt", "algorithm {} unknown", &[&v])),
                        }
                    }
                    _ => {}
                }
            }
            secret.ok_or_else(|| t("Link ohne secret=", "link without secret="))?
        } else {
            input.to_string()
        };
        totp.key = base32(&secret).ok_or_else(|| t("kein gültiges Base32", "not valid Base32"))?;
        if totp.key.is_empty() || !(6..=10).contains(&totp.digits) || totp.period == 0 {
            return Err(t("ungültige Werte", "invalid values").into());
        }
        Ok(totp)
    }

    /// Code für den Unix-Zeitpunkt `unix` (Sekunden).
    pub fn code_at(&self, unix: u64) -> String {
        let counter = (unix / self.period).to_be_bytes();
        let mac = match self.algo {
            Algo::Sha1 => hmac_of::<Hmac<sha1::Sha1>>(&self.key, &counter),
            Algo::Sha256 => hmac_of::<Hmac<sha2::Sha256>>(&self.key, &counter),
            Algo::Sha512 => hmac_of::<Hmac<sha2::Sha512>>(&self.key, &counter),
        };
        let off = (mac[mac.len() - 1] & 0x0f) as usize;
        let bin = u32::from_be_bytes([mac[off] & 0x7f, mac[off + 1], mac[off + 2], mac[off + 3]]) as u64;
        let code = bin % 10u64.pow(self.digits);
        format!("{code:0width$}", width = self.digits as usize)
    }

    /// Aktueller Code und Sekunden bis zum nächsten.
    pub fn now(&self) -> (String, u64) {
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        (self.code_at(unix), self.period - unix % self.period)
    }
}

/// OTP-Modus der Zugangsdaten (`CredentialExtra.otp_mode`): wohin der Code beim Anmelden kommt.
/// 0 = eigenes Feld der Seite (wie bisher), sonst an Kennwort oder Benutzername gehängt, wie es
/// etwa Sophos verlangt (Code direkt hinter dem Kennwort).
pub const MODE_FIELD: u8 = 0;
pub const MODE_AFTER_PASSWORD: u8 = 1;
pub const MODE_BEFORE_PASSWORD: u8 = 2;
pub const MODE_AFTER_USER: u8 = 3;
pub const MODE_BEFORE_USER: u8 = 4;

/// Benutzername und Kennwort mit dem Code nach `mode`; bei `MODE_FIELD` (und Unbekanntem)
/// unverändert.
pub fn combine(user: &str, password: &str, code: &str, mode: u8) -> (String, String) {
    match mode {
        MODE_AFTER_PASSWORD => (user.to_string(), format!("{password}{code}")),
        MODE_BEFORE_PASSWORD => (user.to_string(), format!("{code}{password}")),
        MODE_AFTER_USER => (format!("{user}{code}"), password.to_string()),
        MODE_BEFORE_USER => (format!("{code}{user}"), password.to_string()),
        _ => (user.to_string(), password.to_string()),
    }
}

/// Aktueller Code zum gespeicherten Geheimnis, `None` wenn keins oder ungültig.
pub fn current_code(secret: &str) -> Option<String> {
    Totp::parse(secret).ok().map(|t| t.now().0)
}

/// Prüft einen Code zum Zeitpunkt `unix`; eine Periode davor und danach gilt auch (Uhren gehen
/// nie ganz gleich). Leerzeichen im Code zählen nicht.
pub fn verify(secret: &str, code: &str, unix: u64) -> bool {
    let Ok(t) = Totp::parse(secret) else { return false };
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    !code.is_empty() && [unix.saturating_sub(t.period), unix, unix + t.period].iter().any(|&ts| t.code_at(ts) == code)
}

/// Neues OTP-Geheimnis für die Anmeldung eines Kontos (160 Bit): Base32 zum Abtippen und der
/// `otpauth://totp/`-Link für den QR-Code.
pub fn new_account_secret(issuer: &str, account: &str) -> (String, String) {
    let secret = base32_encode(&crate::dbfile::crypto::random_bytes(20));
    let (issuer, account) = (percent_encode(issuer), percent_encode(account));
    let link = format!("otpauth://totp/{issuer}:{account}?secret={secret}&issuer={issuer}&digits=6&period=30&algorithm=SHA1");
    (secret, link)
}

/// OTP-Geheimnis für den Server verpackt (Spalte `otp_server`), Format: öffentlicher
/// Schlüssel des Servers (32 Byte) || box_seal([Algorithmus][Stellen][Periode u64 BE][Schlüssel]),
/// AAD `otp-server:{user_id}`, Algorithmus 0 = SHA1, 1 = SHA256, 2 = SHA512. Gegenstück im Server:
/// `open_stored` in server/src/otp.rs (gleiche Box-Domäne `rdpm-box`), geprüft von
/// `formulas_match_server` in src/server/client.rs.
pub fn server_blob(server_pub: &[u8], user_id: &str, secret: &str) -> Result<Vec<u8>, String> {
    let t = Totp::parse(secret)?;
    let algo = match t.algo {
        Algo::Sha1 => 0u8,
        Algo::Sha256 => 1,
        Algo::Sha512 => 2,
    };
    let mut plain = vec![algo, t.digits as u8];
    plain.extend(t.period.to_be_bytes());
    plain.extend(&t.key);
    let mut out = server_pub.to_vec();
    out.extend(crate::dbfile::crypto::box_seal(server_pub, &plain, format!("otp-server:{user_id}").as_bytes())?);
    Ok(out)
}

/// Prozentkodierung nach RFC 3986: alles außer `A-Z a-z 0-9 - _ . ~` als UTF-8-Bytes `%XX`.
fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// Gegenstück zu `percent_encode`; was keine gültige Kodierung ist, bleibt stehen.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = |at: usize| b.get(at).and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// RFC 4648 Base32 ohne Padding.
pub(crate) fn base32_encode(data: &[u8]) -> String {
    const A: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let (mut out, mut buf, mut bits) = (String::new(), 0u32, 0u32);
    for b in data {
        buf = (buf << 8) | *b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(A[((buf >> bits) & 31) as usize] as char);
        }
        buf &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(A[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn hmac_of<M: Mac + hmac::digest::KeyInit>(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut m = <M as hmac::digest::KeyInit>::new_from_slice(key).expect("HMAC nimmt jede Schlüssellänge");
    m.update(msg);
    m.finalize().into_bytes().to_vec()
}

/// RFC 4648 Base32 ohne Padding-Pflicht, Groß-/Kleinschreibung egal.
fn base32(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.chars().filter(|c| !c.is_whitespace() && *c != '-' && *c != '=') {
        let v = match c.to_ascii_uppercase() {
            c @ 'A'..='Z' => c as u32 - 'A' as u32,
            c @ '2'..='7' => c as u32 - '2' as u32 + 26,
            _ => return None,
        };
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combine_modes() {
        assert_eq!(combine("pat", "geheim", "123456", MODE_FIELD), ("pat".into(), "geheim".into()));
        assert_eq!(combine("pat", "geheim", "123456", MODE_AFTER_PASSWORD), ("pat".into(), "geheim123456".into()));
        assert_eq!(combine("pat", "geheim", "123456", MODE_BEFORE_PASSWORD), ("pat".into(), "123456geheim".into()));
        assert_eq!(combine("pat", "geheim", "123456", MODE_AFTER_USER), ("pat123456".into(), "geheim".into()));
        assert_eq!(combine("pat", "geheim", "123456", MODE_BEFORE_USER), ("123456pat".into(), "geheim".into()));
        assert_eq!(combine("pat", "geheim", "123456", 99), ("pat".into(), "geheim".into()));
    }

    fn b32(bytes: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let (mut out, mut buf, mut bits) = (String::new(), 0u32, 0u32);
        for b in bytes {
            buf = (buf << 8) | *b as u32;
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(A[((buf >> bits) & 31) as usize] as char);
            }
        }
        if bits > 0 {
            out.push(A[((buf << (5 - bits)) & 31) as usize] as char);
        }
        out
    }

    /// Prüfwerte aus RFC 6238, Anhang B (8 Stellen)
    #[test]
    fn rfc6238_vectors() {
        let sha1 = b32(b"12345678901234567890");
        let sha256 = b32(b"12345678901234567890123456789012");
        let sha512 = b32(b"1234567890123456789012345678901234567890123456789012345678901234");
        let cases: [(u64, &str, &str, &str); 3] =
            [(59, "94287082", "46119246", "90693936"), (1111111109, "07081804", "68084774", "25091201"), (20000000000, "65353130", "77737706", "47863826")];
        for (t, c1, c256, c512) in cases {
            for (secret, algo, want) in [(&sha1, "SHA1", c1), (&sha256, "SHA256", c256), (&sha512, "SHA512", c512)] {
                let link = format!("otpauth://totp/Test:me?secret={secret}&digits=8&algorithm={algo}");
                assert_eq!(Totp::parse(&link).unwrap().code_at(t), want, "{algo} bei {t}");
            }
        }
    }

    #[test]
    fn base32_input_forms() {
        let a = Totp::parse("JBSW Y3DP EHPK 3PXP").unwrap();
        let b = Totp::parse("jbswy3dpehpk3pxp").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.digits, 6);
        assert_eq!(a.code_at(59).len(), 6);
        assert!(Totp::parse("nicht base32!").is_err());
        assert!(Totp::parse("otpauth://hotp/x?secret=JBSWY3DP").is_err());
    }

    /// Prozentkodierte Werte (Padding, Leerzeichen) und ein groß geschriebenes Schema sind gültig,
    /// kaputte Kodierung und fremde Zeichen nur ein Fehler.
    #[test]
    fn link_percent_encoded_and_upper_case() {
        let want = Totp { digits: 8, algo: Algo::Sha256, ..Totp::parse("JBSWY3DPEHPK3PXPJA").unwrap() };
        for link in [
            "otpauth://totp/x?secret=JBSWY3DPEHPK3PXPJA%3D%3D%3D%3D%3D%3D&digits=8&algorithm=SHA256",
            "OTPAUTH://TOTP/x?SECRET=jbsw%20y3dp%20ehpk%203pxp%20ja&Digits=%38&Algorithm=sha256",
        ] {
            assert_eq!(Totp::parse(link).as_ref(), Ok(&want), "{link}");
        }
        for bad in ["otpauth://totp/x?secret=%", "otpauth://totp/x?secret=%C3%B6", "otpauth:/ötp", "otpauth:/ö/totp"] {
            assert!(Totp::parse(bad).is_err(), "{bad}");
        }
    }

    /// Eine Periode davor und danach gilt auch, zwei Perioden später nicht mehr
    #[test]
    fn verify_accepts_neighbour_steps() {
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        let t = 1_111_111_109;
        let code = Totp::parse(secret).unwrap().code_at(t);
        assert!(verify(secret, &code, t));
        assert!(verify(secret, &code, t - 30));
        assert!(verify(secret, &code, t + 30));
        assert!(!verify(secret, &code, t + 60));
        assert!(verify(secret, &format!("{} {}", &code[..3], &code[3..]), t), "Leerzeichen im Code");
        assert!(!verify(secret, "", t));
        assert!(!verify("kein base32!", &code, t));
    }

    #[test]
    fn account_secret_roundtrip() {
        let (secret, link) = new_account_secret("Remoteject", "admin@IT");
        let t = Totp::parse(&secret).unwrap();
        assert_eq!((t.key.len(), t.digits, t.period, t.algo), (20, 6, 30, Algo::Sha1));
        assert!(link.starts_with("otpauth://totp/"), "{link}");
        assert_eq!(Totp::parse(&link).unwrap(), t);
        assert_ne!(new_account_secret("Remoteject", "admin").0, secret);
    }

    /// Sonderzeichen in Aussteller und Konto überstehen den Link, der Schlüssel bleibt lesbar
    #[test]
    fn account_secret_link_encodes_names() {
        let (secret, link) = new_account_secret("Firma #1/2", "jörg+a=b@IT");
        assert!(link.starts_with("otpauth://totp/Firma%20%231%2F2:j%C3%B6rg%2Ba%3Db%40IT?secret="), "{link}");
        assert!(link.contains("&issuer=Firma%20%231%2F2&"), "{link}");
        assert!(!link.contains('#') && !link.contains('ö'), "{link}");
        assert_eq!(Totp::parse(&link).unwrap(), Totp::parse(&secret).unwrap());
    }

    /// Format: öffentlicher Schlüssel des Servers, dann Box mit Algorithmus,
    /// Stellen, Periode und Schlüssel
    #[test]
    fn server_blob_opens_with_server_key() {
        let (sk, pk) = crate::dbfile::crypto::new_box_key();
        let link = format!("otpauth://totp/x?secret={}&digits=8&period=60&algorithm=SHA256", b32(b"12345678901234567890"));
        let blob = server_blob(&pk, "uid-1", &link).unwrap();
        assert_eq!(&blob[..32], pk.as_slice());
        let plain = crate::dbfile::crypto::box_open(&sk, &blob[32..], b"otp-server:uid-1").unwrap();
        let mut want = vec![1u8, 8];
        want.extend(60u64.to_be_bytes());
        want.extend(b"12345678901234567890");
        assert_eq!(plain, want);
        assert!(crate::dbfile::crypto::box_open(&sk, &blob[32..], b"otp-server:uid-2").is_err());
        assert!(server_blob(&pk, "uid-1", "kein base32!").is_err());
    }
}
