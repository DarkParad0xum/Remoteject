//! TLS vor dem internen HTTP-Server, mit rustls 0.23. tiny_http bringt für HTTPS nur das nicht
//! mehr gepflegte rustls 0.20 mit (bekannte Lücke: Endlosschleife durch präparierte Netzwerkdaten,
//! RUSTSEC-2024-0336). Deshalb nimmt der Server TLS-Verbindungen selbst an, entschlüsselt sie
//! und reicht sie an tiny_http auf 127.0.0.1 weiter (ohne TLS).
//!
//! Die echte Adresse des Clients (für Limits und Log) merkt sich `Origins` je lokalem Port der
//! internen Verbindung: tiny_http sieht 127.0.0.1:<port>, der Server schlägt die IP dort nach.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::ServerConnection;

use crate::i18n::{t, tf};
use crate::{Limits, Res};

/// Interner Port -> Adresse des Clients.
pub type Origins = Arc<Mutex<HashMap<u16, IpAddr>>>;

/// Ruhezeit, nach der eine fertige Verbindung geschlossen wird.
const IDLE: Duration = Duration::from_secs(120);
/// Zeit für den Handshake. Wer bis dahin nicht fertig ist, fliegt raus.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Hat der Server die Verbindung beendet, darf der Client so lange noch lesen und auflegen.
const LINGER: Duration = Duration::from_secs(2);
/// Unfertige Handshakes: eigene, knappere Grenzen. Sonst sperren Verbindungen, die nie einen
/// Handshake beginnen, alle anderen aus.
const HANDSHAKE_TOTAL: usize = 128;

/// Nach einem Neustart melden sich alle PCs hinter einer gemeinsamen Adresse gleichzeitig: ein
/// Viertel der Verbindungen je IP darf gerade im Handshake sein.
fn handshake_limits(l: Limits) -> Limits {
    let per_ip = (l.per_ip / 4).max(8);
    Limits { per_ip, total: HANDSHAKE_TOTAL.max(per_ip * 2) }
}

/// Zählschlüssel für Grenzen: IPv6 je /64 (ein Anschluss hat dort beliebig viele Adressen).
pub fn slot_ip(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(std::net::Ipv6Addr::from(u128::from(v6) & (u128::MAX << 64))),
        v4 => v4,
    }
}

pub fn config(cert_pem: &[u8], key_pem: &[u8]) -> Res<Arc<rustls::ServerConfig>> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem).collect::<Result<_, _>>().map_err(|e| tf("Zertifikat nicht lesbar: {}", "Certificate cannot be read: {}", &[&format!("{e:?}")]))?;
    if certs.is_empty() {
        return Err(t("Zertifikat nicht lesbar: keine Zertifikate in der Datei.", "Certificate cannot be read: no certificates in the file.").into());
    }
    let key = PrivateKeyDer::from_pem_slice(key_pem).map_err(|e| tf("Schlüssel des Zertifikats nicht lesbar: {}", "Key of the certificate cannot be read: {}", &[&format!("{e:?}")]))?;
    // ring ist seit rustls 0.23.48 "veraltet", weil ohne Post-Quanten-Schlüsseltausch. Bleibt
    // trotzdem: aws-lc-rs braucht zum Bauen cmake und nasm (Plan: rustls mit ring).
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| tf("Zertifikat und Schlüssel passen nicht: {}", "Certificate and key do not match: {}", &[&e.to_string()]))?;
    Ok(Arc::new(cfg))
}

/// Nimmt TLS-Verbindungen an, bis `stop` gesetzt ist (danach eine Verbindung zum Aufwecken).
pub fn serve(listener: TcpListener, internal: SocketAddr, cfg: Arc<rustls::ServerConfig>, origins: Origins, stop: Arc<AtomicBool>, limits: Limits) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let counts: Arc<Mutex<HashMap<IpAddr, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let pending: Arc<Mutex<HashMap<IpAddr, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        for conn in listener.incoming() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            // Meist sind die Dateideskriptoren knapp: nicht im Kreis drehen
            let Ok(tcp) = conn else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            let Ok(peer) = tcp.peer_addr() else { continue };
            // Bis zum fertigen Handshake zählt die Verbindung in einem eigenen, knappen Topf
            let key = slot_ip(peer.ip());
            let Some(hs) = crate::Slot::take(&pending, key, handshake_limits(limits)) else { continue };
            let (cfg, origins, counts) = (cfg.clone(), origins.clone(), counts.clone());
            // Geht kein Thread mehr, fällt nur diese Verbindung weg
            let _ = std::thread::Builder::new().spawn(move || {
                let _ = relay(tcp, peer.ip(), internal, cfg, &origins, hs, &counts, limits);
            });
        }
    })
}

/// Handshake, fertig bis `end`. `complete_io` kehrte erst danach zurück und sähe die Frist nicht: ein
/// Byte alle paar Sekunden hielte den Platz sonst stundenlang.
fn handshake(conn: &mut ServerConnection, tcp: &mut TcpStream, end: Instant) -> std::io::Result<()> {
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left < Duration::from_millis(1) {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        if conn.wants_write() {
            tcp.set_write_timeout(Some(left))?;
            conn.write_tls(tcp)?;
        } else if !conn.is_handshaking() {
            return Ok(());
        } else {
            tcp.set_read_timeout(Some(left))?;
            if conn.read_tls(tcp)? == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            if let Err(e) = conn.process_new_packets() {
                // Alarm an den Client, wenn er ihn noch nimmt
                let _ = conn.write_tls(tcp);
                return Err(std::io::Error::other(e));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn relay(mut tcp: TcpStream, ip: IpAddr, internal: SocketAddr, cfg: Arc<rustls::ServerConfig>, origins: &Origins, hs: crate::Slot, counts: &Arc<Mutex<HashMap<IpAddr, usize>>>, limits: Limits) -> std::io::Result<()> {
    let _ = tcp.set_nodelay(true);
    let mut conn = ServerConnection::new(cfg).map_err(std::io::Error::other)?;
    // Handshake mit kurzem Zeitlimit, erst danach zählt die Verbindung als richtige
    handshake(&mut conn, &mut tcp, Instant::now() + HANDSHAKE)?;
    drop(hs);
    let Some(_slot) = crate::Slot::take(counts, slot_ip(ip), limits) else { return Ok(()) };
    tcp.set_read_timeout(Some(IDLE))?;
    tcp.set_write_timeout(Some(IDLE))?;
    let mut back = TcpStream::connect(internal)?;
    let _ = back.set_nodelay(true);
    let port = back.local_addr()?.port();
    origins.lock().unwrap_or_else(|p| p.into_inner()).insert(port, ip);
    // Was der Client gleich hinter dem Handshake geschickt hat (meist schon die Anfrage), hat
    // complete_io bereits entschlüsselt: jetzt weitergeben. Sonst wartete die Schleife unten
    // auf neue Daten, und der Client auf seine Antwort.
    let mut early = vec![];
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match conn.reader().read(&mut buf) {
            Ok(0) => break,
            Ok(m) => early.extend_from_slice(&buf[..m]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => break,
        }
    }
    if !early.is_empty() {
        back.write_all(&early)?;
    }
    let shared = Arc::new(Mutex::new((conn, tcp.try_clone()?)));

    // Richtung Server -> Client
    let (shared2, back_r) = (shared.clone(), back.try_clone()?);
    let (up_done, up_ended) = std::sync::mpsc::channel::<()>();
    let down = std::thread::Builder::new().spawn(move || {
        let mut back_r = back_r;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match back_r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let mut g = shared2.lock().unwrap_or_else(|p| p.into_inner());
            let (conn, out) = &mut *g;
            if conn.writer().write_all(&buf[..n]).is_err() || flush_tls(conn, out).is_err() {
                break;
            }
        }
        let mut g = shared2.lock().unwrap_or_else(|p| p.into_inner());
        let (conn, out) = &mut *g;
        conn.send_close_notify();
        let _ = flush_tls(conn, out);
        let _ = out.shutdown(Shutdown::Write);
        drop(g);
        // Ein Client, der danach nicht auflegt, hielte den Platz sonst bis zur Ruhezeit
        if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = up_ended.recv_timeout(LINGER) {
            let _ = shared2.lock().unwrap_or_else(|p| p.into_inner()).1.shutdown(Shutdown::Both);
        }
    })?;

    // Richtung Client -> Server
    let mut tcp_r = tcp;
    let mut back_w = back;
    let mut raw = vec![0u8; 64 * 1024];
    let mut plain = vec![0u8; 64 * 1024];
    // close_notify vom Client: Anfrage ist vollständig, die Antwort darf noch zurück
    let mut half_close = false;
    'outer: loop {
        let n = match tcp_r.read(&mut raw) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let mut forward = vec![];
        {
            let mut g = shared.lock().unwrap_or_else(|p| p.into_inner());
            let (conn, out) = &mut *g;
            let mut rest = &raw[..n];
            while !rest.is_empty() {
                if conn.read_tls(&mut rest).is_err() {
                    break 'outer;
                }
                if conn.process_new_packets().is_err() {
                    // Fehlerhafte Daten: Alarm an den Client schicken und Schluss
                    let _ = flush_tls(conn, out);
                    break 'outer;
                }
                loop {
                    match conn.reader().read(&mut plain) {
                        // close_notify: was davor kam, noch weitergeben
                        Ok(0) => {
                            if !forward.is_empty() {
                                let _ = back_w.write_all(&forward);
                            }
                            half_close = true;
                            break 'outer;
                        }
                        Ok(m) => forward.extend_from_slice(&plain[..m]),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(_) => break 'outer,
                    }
                }
            }
            if flush_tls(conn, out).is_err() {
                break;
            }
        }
        if !forward.is_empty() && back_w.write_all(&forward).is_err() {
            break;
        }
    }
    drop(up_done);
    if half_close {
        // Nur die Richtung zum Server schließen, die Antwort darf noch kurz zurückkommen
        // (das Zeitlimit gilt für denselben Socket, den der Antwort-Thread liest: der endet
        // spätestens danach, auch wenn tiny_http die Verbindung offen hält)
        let _ = back_w.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = back_w.shutdown(Shutdown::Write);
    } else {
        let _ = back_w.shutdown(Shutdown::Both);
    }
    let _ = down.join();
    origins.lock().unwrap_or_else(|p| p.into_inner()).remove(&port);
    Ok(())
}

fn flush_tls(conn: &mut ServerConnection, out: &mut TcpStream) -> std::io::Result<()> {
    while conn.wants_write() {
        conn.write_tls(out)?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wer den Handshake tröpfeln lässt, fliegt nach der Frist raus, nicht erst beim letzten Byte.
    #[test]
    fn dripped_handshake_ends() {
        let (cert, key) = crate::tests::self_signed();
        let mut conn = ServerConnection::new(config(cert.as_bytes(), key.as_bytes()).unwrap()).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let mut srv = l.accept().unwrap().0;
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let drip = std::thread::spawn(move || {
            // Anfang eines langen Handshake-Satzes, danach höchstens 30 s lang ein Byte nach dem anderen
            let _ = c.write_all(&[0x16, 3, 1, 0x20, 0]);
            for _ in 0..1500 {
                if stop2.load(Ordering::SeqCst) || c.write_all(&[1]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let t0 = Instant::now();
        let err = handshake(&mut conn, &mut srv, t0 + Duration::from_millis(300)).unwrap_err();
        let took = t0.elapsed();
        stop.store(true, Ordering::SeqCst);
        drip.join().unwrap();
        // Unix meldet WouldBlock, Windows TimedOut
        assert!(matches!(err.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock), "{err:?}");
        assert!(took < Duration::from_secs(15), "{took:?}");
    }
}
