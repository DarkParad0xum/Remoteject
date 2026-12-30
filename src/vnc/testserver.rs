//! Kleiner VNC-Server für Tests (RFB 3.8, ein Raw-Bild aus vier Farbflächen), nur auf 127.0.0.1.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const SIZE: (u16, u16) = (640, 400);
/// Oben links, oben rechts, unten links, unten rechts
pub const COLORS: [[u8; 3]; 4] = [[200, 30, 30], [30, 160, 60], [40, 80, 200], [240, 240, 240]];

#[derive(Clone)]
pub enum Auth {
    None,
    /// VNC-Kennwort (Typ 2)
    Password(String),
    /// Benutzer und Kennwort im Klartext: VeNCrypt 0.2 Plain (Typ 19/256)
    Plain,
    /// Ebenso über Tight (Typ 16, Unix-Logon 129)
    Unix,
    /// Weist sich mit diesem RSA-Schlüssel aus (Typ 6) und wartet dann auf den des Clients
    Key(Vec<u8>),
}

#[derive(Default, Debug)]
pub struct Log {
    pub clients: usize,
    /// Kennwort stimmte
    pub signed_in: usize,
    pub shared: Option<bool>,
    /// (Keysym, gedrückt)
    pub keys: Vec<(u32, bool)>,
    pub clicks: usize,
    /// Text für die Zwischenablage, je Byte ein Zeichen
    pub cut: Vec<String>,
    /// Aktionen und Formate aus Nachrichten der erweiterten Zwischenablage
    pub extended: Vec<u32>,
    /// Bytes des Clients nach der Frage nach dem Schlüssel
    pub after_key: usize,
    /// Benutzer und Kennwort, die lesbar ankamen
    pub plain: Vec<(String, String)>,
    /// Wünsche nach einer anderen Auflösung
    pub resizes: usize,
    /// Meldungen, die der Server nicht angekündigt hat und die der Client nicht schicken darf
    pub unknown: Vec<u8>,
}

pub struct TestVnc {
    pub port: u16,
    pub log: Arc<Mutex<Log>>,
    out: Arc<Mutex<Option<TcpStream>>>,
    stop: Arc<AtomicBool>,
}

impl TestVnc {
    pub fn start(auth: Auth) -> TestVnc {
        Self::start_on(0, auth)
    }

    pub fn start_on(port: u16, auth: Auth) -> TestVnc {
        Self::start_with(port, auth, false)
    }

    /// `refuses_resize`: kündigt an, dass sich die Auflösung ändern lässt (ExtendedDesktopSize), und
    /// lehnt jeden Wunsch ab. Sonst kennt der Server das gar nicht.
    pub fn start_with(port: u16, auth: Auth, refuses_resize: bool) -> TestVnc {
        let l = TcpListener::bind(("127.0.0.1", port)).expect("Port frei");
        l.set_nonblocking(true).unwrap();
        let s = TestVnc { port: l.local_addr().unwrap().port(), log: Default::default(), out: Default::default(), stop: Default::default() };
        let (log, out, stop) = (s.log.clone(), s.out.clone(), s.stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                if let Ok((c, _)) = l.accept() {
                    c.set_nonblocking(false).unwrap();
                    log.lock().unwrap().clients += 1;
                    *out.lock().unwrap() = c.try_clone().ok();
                    let (log, auth) = (log.clone(), auth.clone());
                    std::thread::spawn(move || {
                        let _ = client(c, &auth, &log, refuses_resize);
                    });
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        s
    }

    /// Text aus der Zwischenablage des Servers, in der alten Nachricht
    pub fn send_cut(&self, text: &[u8]) {
        self.cut_message(text.len() as i32, text);
    }

    /// Kündigt die erweiterte Zwischenablage an, nur für Text. Ohne `notify` schickt noVNC weiter die
    /// alte Nachricht.
    pub fn announce_extended(&self, notify: bool) {
        self.cut_message(-8, &[if notify { 0x1f } else { 0x17 }, 0, 0, 1, 0, 0, 0, 0]);
    }

    fn cut_message(&self, len: i32, body: &[u8]) {
        let mut m = vec![3u8, 0, 0, 0];
        m.extend_from_slice(&len.to_be_bytes());
        m.extend_from_slice(body);
        self.out.lock().unwrap().as_mut().unwrap().write_all(&m).unwrap();
    }

    /// Verbindung vom Server aus beenden
    pub fn kick(&self) {
        if let Some(s) = self.out.lock().unwrap().take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn wait(&self, what: &str, f: impl Fn(&Log) -> bool) {
        let until = Instant::now() + Duration::from_secs(20);
        while !f(&self.log.lock().unwrap()) {
            assert!(Instant::now() < until, "{what}: {:?}", self.log.lock().unwrap());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for TestVnc {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.kick();
    }
}

fn read<const N: usize>(s: &mut TcpStream) -> std::io::Result<[u8; N]> {
    let mut b = [0; N];
    s.read_exact(&mut b)?;
    Ok(b)
}

fn skip(s: &mut TcpStream, n: usize) -> std::io::Result<Vec<u8>> {
    let mut v = vec![0; n];
    s.read_exact(&mut v)?;
    Ok(v)
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

fn client(mut s: TcpStream, auth: &Auth, log: &Mutex<Log>, refuses_resize: bool) -> std::io::Result<()> {
    s.write_all(b"RFB 003.008\n")?;
    assert_eq!(&read::<12>(&mut s)?, b"RFB 003.008\n");
    let kind = match auth {
        Auth::None => 1,
        Auth::Password(_) => 2,
        Auth::Plain => 19,
        Auth::Unix => 16,
        Auth::Key(_) => 6,
    };
    s.write_all(&[1, kind])?;
    assert_eq!(read::<1>(&mut s)?, [kind]);
    match auth {
        Auth::None => {}
        Auth::Password(pw) => {
            let challenge: [u8; 16] = rand::random();
            s.write_all(&challenge)?;
            let answer = read::<16>(&mut s)?;
            let mut key = [0u8; 8];
            for (k, p) in key.iter_mut().zip(pw.as_bytes()) {
                *k = p.reverse_bits();
            }
            let half = |i: usize| crate::proto_other::des_encrypt(key, challenge[i..i + 8].try_into().unwrap());
            if answer != [half(0), half(8)].concat()[..] {
                let why = b"Authentication failed";
                s.write_all(&1u32.to_be_bytes())?;
                s.write_all(&(why.len() as u32).to_be_bytes())?;
                return s.write_all(why);
            }
            log.lock().unwrap().signed_in += 1;
        }
        Auth::Plain | Auth::Unix => {
            let wanted = if matches!(auth, Auth::Plain) {
                s.write_all(&[0, 2])?;
                assert_eq!(read::<2>(&mut s)?, [0, 2]);
                s.write_all(&[0, 1, 0, 0, 1, 0])?;
                256u32
            } else {
                // Keine Tunnel, eine Anmeldeart
                s.write_all(&[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 129])?;
                s.write_all(b"TGHTULGNAUTH")?;
                129
            };
            assert_eq!(read::<4>(&mut s)?, wanted.to_be_bytes());
            let n = read::<8>(&mut s)?;
            let user = skip(&mut s, u32_at(&n, 0) as usize)?;
            let pw = skip(&mut s, u32_at(&n, 4) as usize)?;
            let text = |b: Vec<u8>| String::from_utf8_lossy(&b).into_owned();
            log.lock().unwrap().plain.push((text(user), text(pw)));
        }
        Auth::Key(key) => {
            s.write_all(key)?;
            let mut b = [0u8; 256];
            loop {
                match s.read(&mut b)? {
                    0 => return Ok(()),
                    n => log.lock().unwrap().after_key += n,
                }
            }
        }
    }
    s.write_all(&0u32.to_be_bytes())?;
    log.lock().unwrap().shared = Some(read::<1>(&mut s)?[0] != 0);
    let name = b"Testserver";
    let mut init = Vec::new();
    init.extend_from_slice(&SIZE.0.to_be_bytes());
    init.extend_from_slice(&SIZE.1.to_be_bytes());
    init.extend_from_slice(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 0, 8, 16, 0, 0, 0]);
    init.extend_from_slice(&(name.len() as u32).to_be_bytes());
    init.extend_from_slice(name);
    if matches!(auth, Auth::Unix) {
        // Tight: keine zusätzlichen Nachrichten und Formate
        init.extend_from_slice(&[0; 8]);
    }
    s.write_all(&init)?;
    loop {
        match read::<1>(&mut s)?[0] {
            0 => drop(skip(&mut s, 19)?),
            2 => {
                let n = skip(&mut s, 3)?;
                skip(&mut s, 4 * u16::from_be_bytes([n[1], n[2]]) as usize)?;
            }
            3 => {
                // Nur ganze Bilder beantworten, es ändert sich nichts
                if skip(&mut s, 9)?[0] == 0 {
                    if refuses_resize {
                        s.write_all(&desktop_size(0, 0))?;
                    }
                    s.write_all(&picture())?;
                }
            }
            4 => {
                let b = skip(&mut s, 7)?;
                log.lock().unwrap().keys.push((u32_at(&b, 3), b[0] != 0));
            }
            5 => {
                if skip(&mut s, 5)?[0] & 1 != 0 {
                    log.lock().unwrap().clicks += 1;
                }
            }
            6 => {
                let b = skip(&mut s, 7)?;
                let len = u32_at(&b, 3) as i32;
                let text = skip(&mut s, len.unsigned_abs() as usize)?;
                if len < 0 {
                    log.lock().unwrap().extended.push(u32_at(&text, 0));
                } else {
                    log.lock().unwrap().cut.push(text.iter().map(|c| *c as char).collect());
                }
            }
            251 if refuses_resize => {
                let n = skip(&mut s, 7)?[5];
                skip(&mut s, 16 * n as usize)?;
                log.lock().unwrap().resizes += 1;
                // Vom Client gewünscht (1), verboten (1)
                s.write_all(&desktop_size(1, 1))?;
            }
            other => {
                log.lock().unwrap().unknown.push(other);
                return Ok(());
            }
        }
    }
}

/// Bild mit nur dem Pseudo-Rechteck ExtendedDesktopSize: ein Bildschirm in der festen Größe.
fn desktop_size(reason: u16, status: u16) -> Vec<u8> {
    let mut m = vec![0u8, 0, 0, 1];
    for v in [reason, status, SIZE.0, SIZE.1] {
        m.extend_from_slice(&v.to_be_bytes());
    }
    m.extend_from_slice(&(-308i32).to_be_bytes());
    m.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 1]);
    for v in [0, 0, SIZE.0, SIZE.1] {
        m.extend_from_slice(&v.to_be_bytes());
    }
    m.extend_from_slice(&[0; 4]);
    m
}

fn picture() -> Vec<u8> {
    let (w, h) = (SIZE.0 as usize, SIZE.1 as usize);
    let mut m = vec![0u8, 0, 0, 1, 0, 0, 0, 0];
    m.extend_from_slice(&SIZE.0.to_be_bytes());
    m.extend_from_slice(&SIZE.1.to_be_bytes());
    m.extend_from_slice(&0u32.to_be_bytes());
    for y in 0..h {
        for x in 0..w {
            let c = COLORS[(y * 2 / h) * 2 + x * 2 / w];
            m.extend_from_slice(&[c[0], c[1], c[2], 0]);
        }
    }
    m
}
