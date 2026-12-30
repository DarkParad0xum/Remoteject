//! WebSocket auf der Serverseite (RFC 6455), nur so viel, wie die Brücke (`bridge.rs`) braucht:
//! Binärdaten ohne Erweiterungen. Selbst gebaut statt einer Crate, weil beide Richtungen in je
//! einem Thread laufen (die üblichen Crates halten Lesen und Schreiben in einem Objekt), SHA-1 und
//! Base64 ohnehin da sind und Nutzdaten so stückweise durchgehen, ohne ganze Nachrichten zu puffern.

use std::io::{self, Read, Write};

/// Größter Rahmen, den die Ansicht schicken darf. Eingaben sind wenige Byte groß, nur Text aus der
/// Zwischenablage wird länger (höchstens `vnc::MAX_CLIP`).
pub const MAX_FRAME: u64 = 16 * 1024 * 1024;
/// So viel wird auf einmal gelesen und weitergereicht.
const CHUNK: usize = 64 * 1024;

const OP_CONT: u8 = 0;
const OP_TEXT: u8 = 1;
const OP_BINARY: u8 = 2;
const OP_CLOSE: u8 = 8;
const OP_PING: u8 = 9;
const OP_PONG: u8 = 10;

/// Statuscodes im Close-Rahmen
pub const CLOSE_NORMAL: u16 = 1000;
pub const CLOSE_PROTOCOL: u16 = 1002;
pub const CLOSE_UNSUPPORTED: u16 = 1003;
pub const CLOSE_TOO_BIG: u16 = 1009;
pub const CLOSE_ERROR: u16 = 1011;

/// `Sec-WebSocket-Accept` zum Schlüssel des Browsers; `None`, wenn der Schlüssel keine 16 Byte hat.
pub fn accept_key(key: &str) -> Option<String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use sha1::{Digest, Sha1};
    let key = key.trim();
    if STANDARD.decode(key).ok()?.len() != 16 {
        return None;
    }
    Some(STANDARD.encode(Sha1::digest(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11"))))
}

#[derive(Debug, PartialEq)]
pub enum Frame {
    /// Nutzdaten, schon an den Empfänger weitergereicht
    Data,
    Ping(Vec<u8>),
    Pong,
    Close,
}

#[derive(Debug)]
pub enum WsError {
    /// Verbindung zur Ansicht weg (auch ohne Close-Rahmen)
    Gone,
    /// Regelverstoß, mit diesem Code schließen
    Protocol(u16, &'static str),
    /// Der Empfänger der Nutzdaten (VNC-Server) nimmt nichts mehr an
    Sink(io::Error),
}

/// Liest die Rahmen des Browsers. Nutzdaten gehen stückweise an `sink`.
pub struct Reader<R> {
    inner: R,
    /// Mitten in einer Nachricht aus mehreren Rahmen
    in_message: bool,
    buf: Vec<u8>,
}

impl<R: Read> Reader<R> {
    pub fn new(inner: R) -> Self {
        Reader { inner, in_message: false, buf: vec![0; CHUNK] }
    }

    fn fill(&mut self, n: usize) -> Result<(), WsError> {
        self.inner.read_exact(&mut self.buf[..n]).map_err(|_| WsError::Gone)
    }

    pub fn next(&mut self, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<Frame, WsError> {
        self.fill(2)?;
        let (b0, b1) = (self.buf[0], self.buf[1]);
        let (fin, op) = (b0 & 0x80 != 0, b0 & 0x0f);
        if b0 & 0x70 != 0 {
            return Err(WsError::Protocol(CLOSE_PROTOCOL, "RSV"));
        }
        if b1 & 0x80 == 0 {
            return Err(WsError::Protocol(CLOSE_PROTOCOL, "ohne Maske"));
        }
        let short = (b1 & 0x7f) as u64;
        let control = op & 0x08 != 0;
        if control && (!fin || short > 125) {
            return Err(WsError::Protocol(CLOSE_PROTOCOL, "Steuerrahmen"));
        }
        let len = match short {
            126 => {
                self.fill(2)?;
                let n = u16::from_be_bytes([self.buf[0], self.buf[1]]) as u64;
                if n < 126 {
                    return Err(WsError::Protocol(CLOSE_PROTOCOL, "Länge"));
                }
                n
            }
            127 => {
                self.fill(8)?;
                let mut b = [0u8; 8];
                b.copy_from_slice(&self.buf[..8]);
                let n = u64::from_be_bytes(b);
                if n <= 0xffff || n >> 63 != 0 {
                    return Err(WsError::Protocol(CLOSE_PROTOCOL, "Länge"));
                }
                n
            }
            n => n,
        };
        match op {
            OP_CONT if !self.in_message => return Err(WsError::Protocol(CLOSE_PROTOCOL, "Fortsetzung ohne Anfang")),
            OP_BINARY if self.in_message => return Err(WsError::Protocol(CLOSE_PROTOCOL, "neue Nachricht mitten in einer")),
            OP_TEXT => return Err(WsError::Protocol(CLOSE_UNSUPPORTED, "Text")),
            OP_CONT | OP_BINARY | OP_CLOSE | OP_PING | OP_PONG => {}
            _ => return Err(WsError::Protocol(CLOSE_PROTOCOL, "Opcode")),
        }
        if len > MAX_FRAME {
            return Err(WsError::Protocol(CLOSE_TOO_BIG, "zu groß"));
        }
        self.fill(4)?;
        let mask = [self.buf[0], self.buf[1], self.buf[2], self.buf[3]];
        if control {
            self.fill(len as usize)?;
            unmask(&mut self.buf[..len as usize], mask, 0);
            return match op {
                OP_PING => Ok(Frame::Ping(self.buf[..len as usize].to_vec())),
                OP_PONG => Ok(Frame::Pong),
                _ if len == 1 => Err(WsError::Protocol(CLOSE_PROTOCOL, "Close")),
                _ => Ok(Frame::Close),
            };
        }
        let mut done = 0u64;
        while done < len {
            let want = (len - done).min(CHUNK as u64) as usize;
            let n = match self.inner.read(&mut self.buf[..want]) {
                Ok(0) => return Err(WsError::Gone),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(WsError::Gone),
            };
            unmask(&mut self.buf[..n], mask, done);
            sink(&self.buf[..n]).map_err(WsError::Sink)?;
            done += n as u64;
        }
        self.in_message = !fin;
        Ok(Frame::Data)
    }
}

/// `offset`: Stelle des ersten Bytes in den Nutzdaten des Rahmens.
fn unmask(data: &mut [u8], mask: [u8; 4], offset: u64) {
    for (i, b) in data.iter_mut().enumerate() {
        *b ^= mask[((offset as usize & 3) + i) & 3];
    }
}

fn write_frame(w: &mut dyn Write, op: u8, data: &[u8]) -> io::Result<()> {
    let mut out = Vec::with_capacity(data.len() + 10);
    out.push(0x80 | op);
    match data.len() {
        n if n < 126 => out.push(n as u8),
        n if n <= 0xffff => {
            out.push(126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(data);
    w.write_all(&out)
}

pub fn write_binary(w: &mut dyn Write, data: &[u8]) -> io::Result<()> {
    write_frame(w, OP_BINARY, data)
}

pub fn write_pong(w: &mut dyn Write, data: &[u8]) -> io::Result<()> {
    write_frame(w, OP_PONG, data)
}

pub fn write_close(w: &mut dyn Write, code: u16) -> io::Result<()> {
    write_frame(w, OP_CLOSE, &code.to_be_bytes())
}

/// Rahmen, wie ihn ein Browser schickt (maskiert), für die Tests hier und in `bridge.rs`.
#[cfg(test)]
pub fn client_frame(first: u8, data: &[u8]) -> Vec<u8> {
    let mask = [0x12, 0x34, 0x56, 0x78];
    let mut out = vec![first];
    match data.len() {
        n if n < 126 => out.push(0x80 | n as u8),
        n if n <= 0xffff => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    out.extend(data.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(bytes: &[u8]) -> (Vec<Frame>, Vec<u8>, WsError) {
        let mut r = Reader::new(bytes);
        let (mut frames, mut data) = (Vec::new(), Vec::new());
        loop {
            match r.next(&mut |d| {
                data.extend_from_slice(d);
                Ok(())
            }) {
                Ok(f) => frames.push(f),
                Err(e) => return (frames, data, e),
            }
        }
    }

    fn code(bytes: &[u8]) -> u16 {
        match read_all(bytes).2 {
            WsError::Protocol(c, _) => c,
            other => panic!("Regelverstoß erwartet, kam {other:?}"),
        }
    }

    /// Beispiel aus RFC 6455, Abschnitt 1.3.
    #[test]
    fn accept_key_like_rfc() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ==").as_deref(), Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        assert_eq!(accept_key("a3Vyeg=="), None);
        assert_eq!(accept_key("kein base64!"), None);
    }

    #[test]
    fn data_is_unmasked_in_all_lengths() {
        for n in [0usize, 1, 5, 125, 126, 127, 65_535, 65_536, 200_001] {
            let want: Vec<u8> = (0..n).map(|i| (i * 7 % 251) as u8).collect();
            let (frames, data, end) = read_all(&client_frame(0x82, &want));
            assert_eq!(frames, vec![Frame::Data], "{n}");
            assert!(data == want, "{n} Byte unverändert");
            assert!(matches!(end, WsError::Gone));
        }
    }

    /// Liefert immer nur 3 Byte: die Maske muss über Lesegrenzen hinweg stimmen.
    #[test]
    fn mask_survives_short_reads() {
        struct Slow<'a>(&'a [u8]);
        impl Read for Slow<'_> {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                let n = b.len().min(3).min(self.0.len());
                b[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        let want: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let bytes = client_frame(0x82, &want);
        let mut got = Vec::new();
        Reader::new(Slow(&bytes))
            .next(&mut |d| {
                got.extend_from_slice(d);
                Ok(())
            })
            .unwrap();
        assert_eq!(got, want);
    }

    /// Nachricht aus drei Rahmen, dazwischen ein Ping.
    #[test]
    fn fragments_with_control_frame_between() {
        let mut b = client_frame(0x02, b"ab");
        b.extend(client_frame(0x89, b"hallo"));
        b.extend(client_frame(0x00, b"cd"));
        b.extend(client_frame(0x80, b"ef"));
        b.extend(client_frame(0x82, b"gh"));
        let (frames, data, _) = read_all(&b);
        assert_eq!(frames, vec![Frame::Data, Frame::Ping(b"hallo".to_vec()), Frame::Data, Frame::Data, Frame::Data]);
        assert_eq!(data, b"abcdefgh");
    }

    #[test]
    fn rule_violations_are_refused() {
        assert_eq!(code(&[0x82, 0x01, b'x']), CLOSE_PROTOCOL, "ohne Maske");
        assert_eq!(code(&client_frame(0xC2, b"x")), CLOSE_PROTOCOL, "RSV ohne Erweiterung");
        assert_eq!(code(&client_frame(0x81, b"x")), CLOSE_UNSUPPORTED, "Text");
        assert_eq!(code(&client_frame(0x83, b"x")), CLOSE_PROTOCOL, "unbekannter Opcode");
        assert_eq!(code(&client_frame(0x80, b"x")), CLOSE_PROTOCOL, "Fortsetzung ohne Anfang");
        assert_eq!(code(&client_frame(0x09, b"x")), CLOSE_PROTOCOL, "geteilter Ping");
        assert_eq!(code(&client_frame(0x89, &[0; 126])), CLOSE_PROTOCOL, "zu langer Ping");
        assert_eq!(code(&client_frame(0x88, b"x")), CLOSE_PROTOCOL, "Close mit einem Byte");
        let mut two = client_frame(0x02, b"ab");
        two.extend(client_frame(0x82, b"cd"));
        assert_eq!(code(&two), CLOSE_PROTOCOL, "neue Nachricht vor dem Ende der alten");
        assert_eq!(code(&[0x82, 0xFE, 0, 5, 0, 0, 0, 0]), CLOSE_PROTOCOL, "Länge umständlich kodiert");
    }

    /// Angekündigte Übergröße wird abgewiesen, ohne etwas davon zu lesen oder zu belegen.
    #[test]
    fn oversized_frame_is_refused_up_front() {
        let mut b = vec![0x82, 0xFF];
        b.extend_from_slice(&(MAX_FRAME + 1).to_be_bytes());
        assert_eq!(code(&b), CLOSE_TOO_BIG);
        let mut b = vec![0x82, 0xFF];
        b.extend_from_slice(&u64::MAX.to_be_bytes());
        assert_eq!(code(&b), CLOSE_PROTOCOL);
    }

    #[test]
    fn close_and_sink_errors() {
        assert_eq!(read_all(&client_frame(0x88, &1000u16.to_be_bytes())).0, vec![Frame::Close]);
        assert_eq!(read_all(&client_frame(0x88, b"")).0, vec![Frame::Close]);
        let bytes = client_frame(0x82, b"x");
        let r = Reader::new(&bytes[..]).next(&mut |_| Err(io::ErrorKind::BrokenPipe.into()));
        assert!(matches!(r, Err(WsError::Sink(_))));
    }

    #[test]
    fn server_frames_have_right_headers() {
        let head = |n: usize| {
            let mut v = Vec::new();
            write_binary(&mut v, &vec![7; n]).unwrap();
            assert_eq!(v.len(), n + if n < 126 { 2 } else if n < 65_536 { 4 } else { 10 });
            v[..4.min(v.len())].to_vec()
        };
        assert_eq!(head(2), [0x82, 2, 7, 7]);
        assert_eq!(head(126), [0x82, 126, 0, 126]);
        assert_eq!(head(70_000)[..2], [0x82, 127]);
        let mut v = Vec::new();
        write_close(&mut v, CLOSE_NORMAL).unwrap();
        write_pong(&mut v, b"hi").unwrap();
        assert_eq!(v, [0x88, 2, 0x03, 0xE8, 0x8A, 2, b'h', b'i']);
    }
}
