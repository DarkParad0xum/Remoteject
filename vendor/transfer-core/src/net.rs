//! Lokale Adressen und Verbindungen von einer bestimmten lokalen IP aus
//! (Einstellungen > Verbindung bzw. Seite > Verbindung > Socket an IP binden).

use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

/// IPv4-Adressen dieses Rechners ohne Loopback, wie das Original sie zur Auswahl anbietet.
pub fn local_ipv4s() -> Vec<IpAddr> {
    use std::net::ToSocketAddrs;
    // Den eigenen Rechnernamen auflösen liefert alle Adressen der Netzwerkkarten.
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".into());
    let mut ips: Vec<IpAddr> = (host.as_str(), 0)
        .to_socket_addrs()
        .map(|a| a.map(|s| s.ip()).filter(|ip| ip.is_ipv4() && !ip.is_loopback()).collect())
        .unwrap_or_default();
    ips.sort();
    ips.dedup();
    ips
}

/// `local_ipv4s` einmal je Programmstart, für Auswahllisten, die in jedem Bild gezeichnet werden.
pub fn local_ipv4s_cached() -> &'static [IpAddr] {
    static IPS: std::sync::OnceLock<Vec<IpAddr>> = std::sync::OnceLock::new();
    IPS.get_or_init(local_ipv4s)
}

/// Gilt die IP der Seite, sonst die globale; leer oder unlesbar heißt "Windows wählt".
pub fn resolve_bind(site: Option<&str>, global: Option<&str>) -> Option<IpAddr> {
    let parse = |v: Option<&str>| v.and_then(|s| s.trim().parse::<IpAddr>().ok());
    parse(site).or_else(|| parse(global))
}

/// Adresse im lokalen Netz (privat, Loopback, Link-Local)? Für "im lokalen Netz abschalten".
pub fn is_lan(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(),
        IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00 || (v.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// "Netzwerkfreundliches QoS": DSCP CS1 (Hintergrundverkehr), als TOS-Byte.
pub const QOS_TOS: u32 = 8 << 2;

/// Einstellungen > Verbindung: Optionen für jede TCP-Verbindung (Steuer- und Datenkanal, SFTP).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SockOpts {
    /// TCP-Keepalive nach dieser Ruhezeit.
    pub keepalive: Option<Duration>,
    pub send_buf: Option<usize>,
    pub recv_buf: Option<usize>,
    pub qos: bool,
}

/// Puffergröße aus der Auswahl "(auto detect)", 8 KB ... 1024 KB; None = Windows entscheidet.
pub fn buf_size(idx: usize) -> Option<usize> {
    const KB: [usize; 9] = [8, 16, 32, 64, 128, 256, 512, 768, 1024];
    idx.checked_sub(1).and_then(|i| KB.get(i)).map(|k| k * 1024)
}

/// Optionen setzen. Fehler werden ignoriert: eine Option, die das System nicht kann, soll
/// keine Verbindung verhindern.
pub fn apply(s: &TcpStream, o: &SockOpts) {
    let r = socket2::SockRef::from(s);
    if let Some(t) = o.keepalive {
        let _ = r.set_tcp_keepalive(&socket2::TcpKeepalive::new().with_time(t));
    }
    if let Some(n) = o.send_buf {
        let _ = r.set_send_buffer_size(n);
    }
    if let Some(n) = o.recv_buf {
        let _ = r.set_recv_buffer_size(n);
    }
    if o.qos && s.peer_addr().is_ok_and(|a| a.is_ipv4()) {
        let _ = r.set_tos_v4(QOS_TOS);
    }
}

/// TCP-Verbindung zu `addr`, mit `bind` als lokaler Adresse, sonst wie `TcpStream::connect_timeout`.
pub fn connect_bound(addr: &SocketAddr, bind: Option<IpAddr>, timeout: Duration) -> io::Result<TcpStream> {
    let Some(ip) = bind else { return TcpStream::connect_timeout(addr, timeout) };
    let socket = socket2::Socket::new(socket2::Domain::for_address(*addr), socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
    socket.bind(&SocketAddr::new(ip, 0).into())?;
    socket.connect_timeout(&(*addr).into(), timeout)?;
    Ok(socket.into())
}

/// Wie `connect_bound`, aber für einen Hostnamen: erste Adresse, die antwortet.
pub fn connect_host(host: &str, port: u16, bind: Option<IpAddr>, timeout: Duration) -> io::Result<TcpStream> {
    use std::net::ToSocketAddrs;
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("{host}: no address"));
    for addr in (host, port).to_socket_addrs()? {
        // Gebunden wird nur an eine Adresse derselben Familie
        if bind.is_some_and(|b| b.is_ipv4() != addr.is_ipv4()) {
            continue;
        }
        match connect_bound(&addr, bind, timeout) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_combo_maps_to_bytes() {
        // "(auto detect)", 8 KB ... 1024 KB
        assert_eq!(buf_size(0), None);
        assert_eq!(buf_size(1), Some(8 * 1024));
        assert_eq!(buf_size(4), Some(64 * 1024));
        assert_eq!(buf_size(9), Some(1024 * 1024));
        assert_eq!(buf_size(42), None);
    }

    #[test]
    fn socket_options_reach_the_socket() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let o = SockOpts { keepalive: Some(Duration::from_secs(120 * 60)), send_buf: Some(64 * 1024), recv_buf: Some(1024 * 1024), qos: true };
        apply(&s, &o);
        let r = socket2::SockRef::from(&s);
        assert!(r.keepalive().unwrap(), "TCP-Keepalive an");
        assert_eq!(r.send_buffer_size().unwrap(), 64 * 1024);
        assert_eq!(r.recv_buffer_size().unwrap(), 1024 * 1024);
        assert_eq!(r.tos_v4().unwrap(), QOS_TOS, "DSCP-Markierung gesetzt");
    }

    #[test]
    fn site_ip_wins_over_global() {
        let ip = |s: &str| s.parse::<IpAddr>().ok();
        assert_eq!(resolve_bind(Some("10.0.0.5"), Some("10.0.0.9")), ip("10.0.0.5"));
        assert_eq!(resolve_bind(None, Some("10.0.0.9")), ip("10.0.0.9"));
        assert_eq!(resolve_bind(Some(""), Some("10.0.0.9")), ip("10.0.0.9"), "leer = global");
        assert_eq!(resolve_bind(None, Some("0")), None, "alter Listenindex statt IP: Windows wählt");
        assert_eq!(resolve_bind(None, None), None);
    }

    #[test]
    fn connection_leaves_from_the_bound_address() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // 127.0.0.2: ohne Binden käme die Verbindung von 127.0.0.1
        let bind: IpAddr = "127.0.0.2".parse().unwrap();
        let s = connect_bound(&addr, Some(bind), Duration::from_secs(3)).expect("verbunden");
        assert_eq!(s.local_addr().unwrap().ip(), bind);
        let (_, peer) = listener.accept().unwrap();
        assert_eq!(peer.ip(), bind, "Server sieht die gebundene Adresse");
    }

    #[test]
    fn local_addresses_are_real_ipv4_without_loopback() {
        let ips = local_ipv4s();
        assert!(!ips.is_empty(), "jeder Rechner mit Netz hat mindestens eine");
        assert!(ips.iter().all(|ip| ip.is_ipv4() && !ip.is_loopback()));
    }
}
