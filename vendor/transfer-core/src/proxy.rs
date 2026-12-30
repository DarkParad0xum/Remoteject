//! Proxy (Einstellungen > Proxy, Seite > Allgemein > Proxy-Server): SOCKS5, SOCKS4/4a und
//! HTTP CONNECT für FTP-Steuer- und Datenverbindungen und SFTP.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    #[default]
    Socks5,
    Socks4,
    Http,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Socks5, Kind::Socks4, Kind::Http];
    pub fn label(self) -> &'static str {
        match self {
            Kind::Socks5 => "SOCKS5",
            Kind::Socks4 => "SOCKS4",
            Kind::Http => "HTTP CONNECT",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Proxy {
    pub name: String,
    pub kind: Kind,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pass: String,
}

fn err(kind: &str, msg: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{kind}: {msg}"))
}

/// TCP-Verbindung zu `host:port` über den Proxy. `bind`: lokale Adresse zum Proxy hin.
pub fn connect(p: &Proxy, host: &str, port: u16, bind: Option<std::net::IpAddr>, timeout: Duration) -> io::Result<TcpStream> {
    let mut s = crate::net::connect_host(&p.host, p.port, bind, timeout).map_err(|e| err(p.kind.label(), format!("{}:{}: {e}", p.host, p.port)))?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    match p.kind {
        Kind::Socks5 => socks5(&mut s, p, host, port)?,
        Kind::Socks4 => socks4(&mut s, p, host, port)?,
        Kind::Http => http(&mut s, p, host, port)?,
    }
    Ok(s)
}

fn socks5(s: &mut TcpStream, p: &Proxy, host: &str, port: u16) -> io::Result<()> {
    const K: &str = "SOCKS5";
    let auth = !p.user.is_empty();
    s.write_all(if auth { &[5, 2, 0, 2] } else { &[5, 1, 0] })?;
    let mut r = [0u8; 2];
    s.read_exact(&mut r)?;
    match r {
        [5, 0] => {}
        [5, 2] if auth => {
            let (u, pw) = (p.user.as_bytes(), p.pass.as_bytes());
            let mut m = vec![1, u.len().min(255) as u8];
            m.extend_from_slice(&u[..u.len().min(255)]);
            m.push(pw.len().min(255) as u8);
            m.extend_from_slice(&pw[..pw.len().min(255)]);
            s.write_all(&m)?;
            s.read_exact(&mut r)?;
            if r[1] != 0 {
                return Err(err(K, "authentication failed"));
            }
        }
        _ => return Err(err(K, "no acceptable authentication method")),
    }
    let mut m = vec![5, 1, 0];
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v)) => {
            m.push(1);
            m.extend_from_slice(&v.octets());
        }
        Ok(std::net::IpAddr::V6(v)) => {
            m.push(4);
            m.extend_from_slice(&v.octets());
        }
        Err(_) => {
            m.push(3);
            m.push(host.len().min(255) as u8);
            m.extend_from_slice(&host.as_bytes()[..host.len().min(255)]);
        }
    }
    m.extend_from_slice(&port.to_be_bytes());
    s.write_all(&m)?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head)?;
    if head[1] != 0 {
        return Err(err(K, format!("connection refused (code {})", head[1])));
    }
    // Gebundene Adresse überspringen
    let rest = match head[3] {
        1 => 4 + 2,
        4 => 16 + 2,
        3 => {
            let mut n = [0u8; 1];
            s.read_exact(&mut n)?;
            n[0] as usize + 2
        }
        _ => return Err(err(K, "bad reply")),
    };
    let mut skip = vec![0u8; rest];
    s.read_exact(&mut skip)
}

fn socks4(s: &mut TcpStream, p: &Proxy, host: &str, port: u16) -> io::Result<()> {
    const K: &str = "SOCKS4";
    let mut m = vec![4, 1];
    m.extend_from_slice(&port.to_be_bytes());
    // SOCKS4a: unbekannte IP 0.0.0.1 und den Namen hinten anhängen
    let ip = host.parse::<std::net::Ipv4Addr>().ok();
    m.extend_from_slice(&ip.map(|v| v.octets()).unwrap_or([0, 0, 0, 1]));
    m.extend_from_slice(p.user.as_bytes());
    m.push(0);
    if ip.is_none() {
        m.extend_from_slice(host.as_bytes());
        m.push(0);
    }
    s.write_all(&m)?;
    let mut r = [0u8; 8];
    s.read_exact(&mut r)?;
    if r[1] != 90 {
        return Err(err(K, format!("connection refused (code {})", r[1])));
    }
    Ok(())
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn http(s: &mut TcpStream, p: &Proxy, host: &str, port: u16) -> io::Result<()> {
    const K: &str = "HTTP CONNECT";
    let target = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if !p.user.is_empty() {
        req.push_str(&format!("Proxy-Authorization: Basic {}\r\n", base64(format!("{}:{}", p.user, p.pass).as_bytes())));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes())?;
    // Antwortkopf Byte für Byte lesen, damit nichts von den Nutzdaten verschluckt wird
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut b)? == 0 || head.len() > 8192 {
            return Err(err(K, "connection closed"));
        }
        head.push(b[0]);
    }
    let status = String::from_utf8_lossy(&head);
    let line = status.lines().next().unwrap_or("");
    if line.split_whitespace().nth(1) != Some("200") {
        return Err(err(K, line));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn p(kind: Kind, port: u16, user: &str) -> Proxy {
        Proxy { name: "p".into(), kind, host: "127.0.0.1".into(), port, user: user.into(), pass: if user.is_empty() { String::new() } else { "geheim".into() } }
    }

    /// Mini-Proxy: prüft den Handschlag mit `check` und schickt danach "hallo".
    fn serve(check: impl FnOnce(&mut TcpStream) + Send + 'static) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            check(&mut s);
            s.write_all(b"hallo").unwrap();
        });
        port
    }

    fn read_n(s: &mut TcpStream, n: usize) -> Vec<u8> {
        let mut b = vec![0u8; n];
        s.read_exact(&mut b).unwrap();
        b
    }

    fn greeting(mut s: TcpStream) -> String {
        let mut b = [0u8; 5];
        s.read_exact(&mut b).unwrap();
        String::from_utf8_lossy(&b).into_owned()
    }

    #[test]
    fn socks5_with_password_and_host_name() {
        let port = serve(|s| {
            assert_eq!(read_n(s, 4), [5, 2, 0, 2], "Angebot: ohne und mit Passwort");
            s.write_all(&[5, 2]).unwrap();
            assert_eq!(read_n(s, 2), [1, 4]);
            assert_eq!(read_n(s, 4), b"anna");
            assert_eq!(read_n(s, 1), [6]);
            assert_eq!(read_n(s, 6), b"geheim");
            s.write_all(&[1, 0]).unwrap();
            assert_eq!(read_n(s, 5), [5, 1, 0, 3, 11]);
            assert_eq!(read_n(s, 11), b"ftp.example");
            assert_eq!(read_n(s, 2), [0, 21]);
            s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
        });
        let s = connect(&p(Kind::Socks5, port, "anna"), "ftp.example", 21, None, Duration::from_secs(5)).unwrap();
        assert_eq!(greeting(s), "hallo");
    }

    #[test]
    fn socks5_refusal_is_an_error() {
        let port = serve(|s| {
            let _ = read_n(s, 3);
            s.write_all(&[5, 0]).unwrap();
            let _ = read_n(s, 4 + 1 + 1 + 2);
            s.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
        });
        let e = connect(&p(Kind::Socks5, port, ""), "x", 21, None, Duration::from_secs(5)).unwrap_err();
        assert!(e.to_string().contains("SOCKS5"), "{e}");
    }

    #[test]
    fn socks4a_sends_the_host_name() {
        let port = serve(|s| {
            assert_eq!(read_n(s, 8), [4, 1, 0, 21, 0, 0, 0, 1]);
            assert_eq!(read_n(s, 5), b"anna\0");
            assert_eq!(read_n(s, 12), b"ftp.example\0");
            s.write_all(&[0, 90, 0, 0, 0, 0, 0, 0]).unwrap();
        });
        let s = connect(&p(Kind::Socks4, port, "anna"), "ftp.example", 21, None, Duration::from_secs(5)).unwrap();
        assert_eq!(greeting(s), "hallo");
    }

    #[test]
    fn http_connect_with_basic_auth() {
        let port = serve(|s| {
            let mut req = Vec::new();
            while !req.ends_with(b"\r\n\r\n") {
                req.extend(read_n(s, 1));
            }
            let req = String::from_utf8(req).unwrap();
            assert!(req.starts_with("CONNECT ftp.example:21 HTTP/1.1\r\n"), "{req}");
            assert!(req.contains("Proxy-Authorization: Basic YW5uYTpnZWhlaW0=\r\n"), "{req}");
            s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").unwrap();
        });
        let s = connect(&p(Kind::Http, port, "anna"), "ftp.example", 21, None, Duration::from_secs(5)).unwrap();
        assert_eq!(greeting(s), "hallo");
    }
}
