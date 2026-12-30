//! Adressen zerlegen: das Ziel einer Verbindung ist Hostname, IP oder Webadresse, mit oder ohne Port.
//! Alle Stellen, die nur den Host brauchen (Ping, Sitzungen, Importe), nehmen diese Funktionen, sonst
//! geht IPv6 an einer davon verloren.

/// Host und Port. IPv6 steht mit Port in eckigen Klammern (`[fe80::1]:3390`), zurück kommt es ohne;
/// ohne Klammern ist eine Adresse mit mehreren Doppelpunkten IPv6 ganz ohne Port.
pub fn split_port(s: &str) -> (String, Option<u16>) {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').unwrap_or((rest, ""));
        return (host.trim().to_string(), tail.strip_prefix(':').and_then(|p| p.trim().parse().ok()));
    }
    match s.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') && !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => (host.trim().to_string(), port.parse().ok()),
        _ => (s.to_string(), None),
    }
}

/// Nur der Host eines Ziels: ohne Schema, Anmeldung, Pfad und Port, IPv6 ohne Klammern.
pub fn host_of(target: &str) -> String {
    let s = target.trim();
    let (url, rest) = s.split_once("://").map(|(_, r)| (true, r)).unwrap_or((false, s));
    let rest = rest.split(['/', '?', '#']).next().unwrap_or("");
    let rest = if url { rest.rsplit_once('@').map(|(_, h)| h).unwrap_or(rest) } else { rest };
    split_port(rest).0
}

/// Host für eine Adresse mit Port oder in einer URL: IPv6 bekommt Klammern.
pub fn bracketed(host: &str) -> String {
    let h = host.trim();
    if h.contains(':') && !h.starts_with('[') {
        format!("[{h}]")
    } else {
        h.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_ports() {
        for (s, host, port) in [
            ("srv1", "srv1", None),
            (" srv1:3390 ", "srv1", Some(3390)),
            ("10.0.0.5:22", "10.0.0.5", Some(22)),
            ("fe80::1", "fe80::1", None),
            ("[fe80::1]", "fe80::1", None),
            ("[2001:db8::7]:3390", "2001:db8::7", Some(3390)),
            ("srv1:", "srv1:", None),
            ("srv1:rdp", "srv1:rdp", None),
            ("", "", None),
        ] {
            assert_eq!(split_port(s), (host.to_string(), port), "{s}");
        }
        for (s, host) in [
            ("https://nas.firma.local:5001/ui?x=1", "nas.firma.local"),
            ("https://[2001:db8::7]:8443/", "2001:db8::7"),
            ("https://user:pw@nas/x", "nas"),
            ("http://nas?u=a:b", "nas"),
            ("2001:db8::7", "2001:db8::7"),
            ("srv1/admin", "srv1"),
        ] {
            assert_eq!(host_of(s), host, "{s}");
        }
        assert_eq!(bracketed("fe80::1"), "[fe80::1]");
        assert_eq!(bracketed("[fe80::1]"), "[fe80::1]");
        assert_eq!(bracketed("srv1"), "srv1");
    }
}
