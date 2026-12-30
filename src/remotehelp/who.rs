//! Ist ein PC erreichbar und wer ist daran angemeldet? Wenige Abfragen gleichzeitig im Hintergrund.

use crate::wts::{WtsCred, WtsSession, ST_ACTIVE};
use std::collections::VecDeque;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// So viele PCs werden höchstens gleichzeitig gefragt
const WORKERS: usize = 8;

#[derive(Clone, PartialEq, Debug)]
pub struct User {
    pub domain: String,
    pub name: String,
    pub session: u32,
}

/// Antwort eines PCs. `users: None`: er läuft, gibt die Sitzungen aber nicht heraus.
#[derive(Clone, PartialEq, Debug)]
pub struct Seen {
    pub online: bool,
    pub users: Option<Vec<User>>,
}

pub type Ask = Arc<dyn Fn(&str, Option<&WtsCred>) -> Seen + Send + Sync>;

/// Benutzer mit aktiver Sitzung. Getrennte zählen nicht: dort sieht niemand die Anfrage. `None`, wenn
/// das Recht fehlt: jeder PC hat mindestens die Sitzung der Dienste, und zu einer aktiven gehört ein Name.
fn active(list: Vec<WtsSession>) -> Option<Vec<User>> {
    if list.is_empty() || list.iter().any(|s| s.state == ST_ACTIVE && s.user.is_empty()) {
        return None;
    }
    Some(list.into_iter().filter(|s| s.state == ST_ACTIVE).map(|s| User { domain: s.domain, name: s.user, session: s.id }).collect())
}

/// Antwortet der PC auf dem Port der Remoteunterstützung (DCOM) oder dem der Sitzungsabfrage?
fn reachable(host: &str) -> bool {
    [135u16, 445].into_iter().any(|port| {
        let Ok(addrs) = (host, port).to_socket_addrs() else { return false };
        addrs.take(2).any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(1)).is_ok())
    })
}

/// Fragt den PC, ohne `cred` mit der Windows-Anmeldung.
pub fn ask(host: &str, cred: Option<&WtsCred>) -> Seen {
    if !reachable(host) {
        return Seen { online: false, users: None };
    }
    Seen { online: true, users: crate::wts::as_user(cred, || crate::wts::list_sessions(host)).ok().and_then(active) }
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<(String, String)>,
    running: usize,
}

/// Warteschlange der Abfragen; verworfen fängt sie nichts Neues mehr an.
pub struct Probe {
    queue: Arc<Mutex<Queue>>,
    tx: Sender<(String, Seen)>,
    pub rx: Receiver<(String, Seen)>,
}

impl Default for Probe {
    fn default() -> Self {
        let (tx, rx) = channel();
        Probe { queue: Default::default(), tx, rx }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).jobs.clear();
    }
}

impl Probe {
    /// Stellt PCs (Kennung, Hostname) an und startet dafür Arbeiter.
    pub fn add(&self, jobs: Vec<(String, String)>, ask: &Ask, cred: Option<&WtsCred>, ctx: &egui::Context) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.jobs.extend(jobs);
        while q.running < WORKERS.min(q.jobs.len()) {
            q.running += 1;
            let (queue, tx, ask, cred, ctx) = (self.queue.clone(), self.tx.clone(), ask.clone(), cred.cloned(), ctx.clone());
            std::thread::spawn(move || loop {
                let job = {
                    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                    let job = q.jobs.pop_front();
                    if job.is_none() {
                        q.running -= 1;
                    }
                    job
                };
                let Some((key, host)) = job else { return };
                let seen = ask(&host, cred.as_ref());
                let _ = tx.send((key, seen));
                ctx.request_repaint();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    #[test]
    fn only_active_users_count() {
        let s = |id, state, user: &str| WtsSession { id, state, user: user.into(), domain: "FIRMA".into(), ..Default::default() };
        let v = active(vec![s(0, 4, ""), s(1, 0, "max.mustermann"), s(2, 4, "getrennt"), s(3, 1, "")]);
        assert_eq!(v, Some(vec![User { domain: "FIRMA".into(), name: "max.mustermann".into(), session: 1 }]));
        assert_eq!(active(vec![s(0, 4, ""), s(1, 1, "")]), Some(vec![]), "Anmeldebildschirm");
        assert_eq!((active(vec![]), active(vec![s(0, 4, ""), s(1, 0, "")])), (None, None), "ohne Recht");
    }

    #[test]
    fn unknown_host_is_offline() {
        assert_eq!(ask("rdpm-test.invalid", None), Seen { online: false, users: None });
    }

    /// Alle werden gefragt, nie mehr als `WORKERS` zugleich; nach dem Verwerfen kommt nichts Neues dran.
    #[test]
    fn queue_is_limited_and_stops() {
        let (now, most, done) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (n, m, d) = (now.clone(), most.clone(), done.clone());
        let ask: Ask = Arc::new(move |_, _| {
            m.fetch_max(n.fetch_add(1, SeqCst) + 1, SeqCst);
            std::thread::sleep(Duration::from_millis(20));
            n.fetch_sub(1, SeqCst);
            d.fetch_add(1, SeqCst);
            Seen { online: true, users: None }
        });
        let jobs = |c: usize| (0..c).map(|i| (format!("pc{i}"), format!("pc{i}"))).collect::<Vec<_>>();
        let p = Probe::default();
        p.add(jobs(20), &ask, None, &egui::Context::default());
        p.add(jobs(10), &ask, None, &egui::Context::default());
        for _ in 0..30 {
            p.rx.recv_timeout(Duration::from_secs(10)).expect("Antwort");
        }
        assert!((2..=WORKERS).contains(&most.load(SeqCst)), "{most:?}");
        p.add(jobs(200), &ask, None, &egui::Context::default());
        drop(p);
        std::thread::sleep(Duration::from_millis(200));
        assert!(done.load(SeqCst) <= 30 + 2 * WORKERS, "{done:?}");
        assert_eq!(now.load(SeqCst), 0);
    }
}
