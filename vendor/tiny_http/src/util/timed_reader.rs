//! Geändert: im Original nicht vorhanden. Fristen beim Lesen einer Verbindung.

use std::io::{Error as IoError, ErrorKind, Read, Result as IoResult};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::RefinedTcpStream;

#[derive(Clone, Copy)]
enum Limit {
    /// So lange darf gar nichts ankommen
    Stall(Duration),
    /// Bis dahin muss alles da sein, egal wie es tröpfelt
    Until(Instant),
    /// Abgelaufen. Bleibt so: der Rest eines Bodys darf nicht als nächste Anfrage gelten.
    Expired,
}

/// Frist einer Verbindung, gemeinsam für den Leser, `ClientConnection` und die laufende Anfrage.
#[derive(Clone)]
pub(crate) struct Deadline(Arc<Mutex<Limit>>);

impl Deadline {
    pub(crate) fn new(stall: Duration) -> Deadline {
        Deadline(Arc::new(Mutex::new(Limit::Stall(stall))))
    }

    fn set(&self, limit: Limit) {
        let mut l = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*l, Limit::Expired) {
            *l = limit;
        }
    }

    pub(crate) fn stall(&self, d: Duration) {
        self.set(Limit::Stall(d));
    }

    pub(crate) fn within(&self, d: Duration) {
        self.set(Limit::Until(Instant::now() + d));
    }

    /// Zeit für den nächsten Leseaufruf, `None`: abgelaufen.
    fn left(&self) -> Option<Duration> {
        match *self.0.lock().unwrap_or_else(|e| e.into_inner()) {
            Limit::Stall(d) => Some(d),
            Limit::Until(end) => Some(end.saturating_duration_since(Instant::now())),
            Limit::Expired => None,
        }
        .filter(|d| !d.is_zero())
    }
}

pub(crate) struct TimedReader {
    stream: RefinedTcpStream,
    deadline: Deadline,
}

impl TimedReader {
    pub(crate) fn new(stream: RefinedTcpStream, deadline: Deadline) -> TimedReader {
        TimedReader { stream, deadline }
    }
}

impl Read for TimedReader {
    fn read(&mut self, buf: &mut [u8]) -> IoResult<usize> {
        if let Some(left) = self.deadline.left() {
            // Unter einer Millisekunde rundet das System auf null, und null heißt "ohne Grenze"
            self.stream.set_read_timeout(left.max(Duration::from_millis(1)))?;
            match self.stream.read(buf) {
                // Unix meldet WouldBlock, Windows TimedOut
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                r => return r,
            }
        }
        self.deadline.set(Limit::Expired);
        Err(IoError::new(ErrorKind::TimedOut, "read deadline exceeded"))
    }
}
