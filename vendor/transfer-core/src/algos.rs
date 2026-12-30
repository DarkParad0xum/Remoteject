//! SFTP-Verfahren (Einstellungen > Verbindung > SFTP-Verschlüsselung, Seite > SFTP): nur was
//! russh kann, ab Werk die heute sicheren, mit Schutz gegen Listen, die nie verbinden.

/// Verschlüsselungsverfahren; die ersten `CIPHERS_ON` sind ab Werk an.
pub const CIPHERS: &[&str] = &[
    "chacha20-poly1305@openssh.com", "aes256-gcm@openssh.com", "aes128-gcm@openssh.com", "aes256-ctr", "aes192-ctr", "aes128-ctr",
    "aes256-cbc", "aes192-cbc", "aes128-cbc",
];
pub const CIPHERS_ON: usize = 6;

pub const MACS: &[&str] = &[
    "hmac-sha2-512-etm@openssh.com", "hmac-sha2-256-etm@openssh.com", "hmac-sha2-512", "hmac-sha2-256", "hmac-sha1-etm@openssh.com", "hmac-sha1",
];
pub const MACS_ON: usize = 4;

/// Schlüsselaustausch in der Reihenfolge von OpenSSH; group-exchange zuletzt (ProFTPD mod_sftp
/// scheitert sonst).
pub const KEX: &[&str] = &[
    "mlkem768x25519-sha256", "curve25519-sha256", "curve25519-sha256@libssh.org", "ecdh-sha2-nistp256", "ecdh-sha2-nistp384",
    "ecdh-sha2-nistp521", "diffie-hellman-group16-sha512", "diffie-hellman-group18-sha512", "diffie-hellman-group17-sha512",
    "diffie-hellman-group15-sha512", "diffie-hellman-group14-sha256", "diffie-hellman-group-exchange-sha256",
    "diffie-hellman-group14-sha1", "diffie-hellman-group-exchange-sha1", "diffie-hellman-group1-sha1",
];
pub const KEX_ON: usize = 12;

/// Was eine SFTP-Verbindung anbietet.
#[derive(Clone, Debug, PartialEq)]
pub struct Algos {
    pub cipher: Vec<String>,
    pub mac: Vec<String>,
    pub kex: Vec<String>,
    /// zlib anbieten (Einstellungen > Übertragung > Kompression, Seite > SFTP).
    pub compress: bool,
}

impl Default for Algos {
    fn default() -> Self {
        Algos { cipher: chosen(None, CIPHERS, CIPHERS_ON), mac: chosen(None, MACS, MACS_ON), kex: chosen(None, KEX, KEX_ON), compress: false }
    }
}

impl Algos {
    /// Aus den gespeicherten Listen (Schlüssel ...CipherList2, ...MACList2, ...KEXList2).
    pub fn from_stored(cipher: Option<&str>, mac: Option<&str>, kex: Option<&str>, compress: bool) -> Algos {
        Algos { cipher: chosen(cipher, CIPHERS, CIPHERS_ON), mac: chosen(mac, MACS, MACS_ON), kex: chosen(kex, KEX, KEX_ON), compress }
    }
}

/// Gespeicherte Liste ("name=c,name=u") als Häkchenliste: nur bekannte Namen in der
/// gespeicherten Reihenfolge, fehlende bekannte hinten mit ihrem Standard.
pub fn items(stored: Option<&str>, all: &[&str], n_on: usize) -> Vec<(String, bool)> {
    let mut v: Vec<(String, bool)> = Vec::new();
    for p in stored.unwrap_or("").split(',') {
        if let Some((n, s)) = p.trim().split_once('=') {
            if all.contains(&n) && !v.iter().any(|(x, _)| x == n) {
                v.push((n.to_string(), s == "c"));
            }
        }
    }
    for (i, n) in all.iter().enumerate() {
        if !v.iter().any(|(x, _)| x == n) {
            v.push((n.to_string(), i < n_on));
        }
    }
    v
}

/// Was angeboten wird: die angehakten in ihrer Reihenfolge, group-exchange zuletzt. Ist alles
/// abgewählt, gilt der Standard, damit überhaupt eine Verbindung möglich bleibt.
pub fn chosen(stored: Option<&str>, all: &[&str], n_on: usize) -> Vec<String> {
    let mut v: Vec<String> = items(stored, all, n_on).into_iter().filter(|(_, on)| *on).map(|(n, _)| n).collect();
    if v.is_empty() {
        v = all[..n_on].iter().map(|s| s.to_string()).collect();
    }
    let (gex, rest): (Vec<String>, Vec<String>) = v.into_iter().partition(|n| n.contains("group-exchange"));
    rest.into_iter().chain(gex).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_name_is_known_to_russh() {
        for c in CIPHERS {
            assert!(russh::cipher::Name::try_from(*c).is_ok(), "{c}");
        }
        for m in MACS {
            assert!(russh::mac::Name::try_from(*m).is_ok(), "{m}");
        }
        for k in KEX {
            assert!(russh::kex::Name::try_from(*k).is_ok(), "{k}");
        }
    }

    #[test]
    fn stored_list_keeps_order_drops_unknown_adds_new() {
        // Aus einer alten Liste: arcfour gibt es nicht, aes128-ctr steht vorn
        let v = items(Some("arcfour=c,aes128-ctr=c,aes256-ctr=u"), CIPHERS, CIPHERS_ON);
        assert_eq!(v[0], ("aes128-ctr".to_string(), true));
        assert_eq!(v[1], ("aes256-ctr".to_string(), false));
        assert_eq!(v.len(), CIPHERS.len(), "fehlende bekannte hinten angehängt");
        assert!(v.contains(&("chacha20-poly1305@openssh.com".to_string(), true)), "neue mit Standard");
        assert!(v.contains(&("aes128-cbc".to_string(), false)));
    }

    #[test]
    fn nothing_stored_means_defaults() {
        assert_eq!(chosen(None, MACS, MACS_ON), MACS[..MACS_ON].to_vec());
    }

    #[test]
    fn all_off_falls_back_to_defaults() {
        let stored = MACS.iter().map(|m| format!("{m}=u")).collect::<Vec<_>>().join(",");
        assert_eq!(chosen(Some(&stored), MACS, MACS_ON), MACS[..MACS_ON].to_vec());
    }

    #[test]
    fn group_exchange_always_last() {
        let v = chosen(Some("diffie-hellman-group-exchange-sha256=c,curve25519-sha256=c"), KEX, KEX_ON);
        assert_eq!(v.last().unwrap(), "diffie-hellman-group-exchange-sha256");
        assert_eq!(v[0], "curve25519-sha256");
    }
}
