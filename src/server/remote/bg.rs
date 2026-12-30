//! Ein Speichervorgang, ohne das Fenster anzuhalten:
//!
//! 1. Thread: sperren, neuesten Stand holen und prüfen (`run`)
//! 2. UI-Thread, in einem Stück: Stand übernehmen, ändern, Kopie zum Hochladen ziehen (`open_bg`,
//!    `send_bg`)
//! 3. Thread: hochladen, entsperren; der UI-Thread merkt sich den neuen Stand oder nimmt die Änderung
//!    zurück (`finish_bg`)
//!
//! Die Sperre gehört am Server dem Konto, nicht dem Vorgang: ein alter Thread könnte die des nächsten
//! lösen. Deshalb beginnt einer erst, wenn der Thread davor beendet ist (`Slot::tail`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use super::*;

/// So lange hält der Thread die Sperre höchstens für den UI-Thread bereit (der kann in einem
/// Dateidialog von Windows stehen)
const UI_WAIT: Duration = Duration::from_secs(20);
/// Kommt der UI-Thread später als so, nimmt er nicht mehr an: bis `UI_WAIT` muss er fertig sein
const UI_LATE: Duration = Duration::from_secs(5);
/// Fällt das Netz nach dem Sperren aus: so lange versucht der Thread zu entsperren (danach ist die
/// Sperre am Server ohnehin abgelaufen), in diesem Abstand
const UNLOCK_FOR: Duration = Duration::from_secs(120);
const UNLOCK_EVERY: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });

/// Temp-Datei, weg mit dem letzten Besitzer.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        remove_temp(&self.0);
    }
}

/// Neuerer Stand vom Server, geprüft, mit seiner Revision
type Newer = Option<(Temp, String)>;

/// Was der Thread meldet.
enum Say {
    /// Jemand anderes speichert gerade
    Holder(String),
    /// Gesperrt und geholt, der UI-Thread ist dran
    Open(Newer, Instant),
    Done(Result<(), (Fault, Newer)>),
}

enum Order {
    Upload(Upload),
    /// Nicht mehr gebraucht: aufwachen und entsperren
    Cancel,
}

struct Upload {
    up: Temp,
    rev: String,
    base: String,
    #[cfg(test)]
    hook: Option<Box<dyn FnOnce() + Send>>,
}

enum Stage {
    Opening(Option<String>),
    /// Neuerer Stand, seit wann der Thread wartet
    Open(Newer, Instant),
    /// Zwischen `open_bg` und `send_bg`: Änderungen gehen gesammelt in die Cache-Kopie
    Change(OpenChange, Temp),
    /// Lädt als diese Revision hoch; `Temp` hält die Kopie davor bis zum Ergebnis
    Sending(OpenChange, #[allow(dead_code)] Temp, String),
}

struct Bg {
    rx: mpsc::Receiver<Say>,
    stage: Stage,
    worker: Worker,
}

/// Thread mit seiner Verbindung. Fällt `tx` weg, wacht er beim Warten sofort auf und gibt sie zurück.
struct Worker {
    tx: mpsc::Sender<Order>,
    abort: Arc<AtomicBool>,
    thread: JoinHandle<HttpRemote>,
}

impl Worker {
    fn stop(self) -> JoinHandle<HttpRemote> {
        self.abort.store(true, Ordering::Relaxed);
        self.thread
    }
}

/// Thread des vorigen Vorgangs: entsperrt noch
enum Tail {
    Running(Worker),
    Stopped(JoinHandle<HttpRemote>),
}

#[derive(Default)]
pub(super) struct Slot {
    now: RefCell<Option<Bg>>,
    tail: RefCell<Option<Tail>>,
    /// Beginnt, sobald `tail` beendet ist
    wanted: RefCell<Option<egui::Context>>,
    /// Ergebnis, das `bg_state` noch melden muss
    late: RefCell<Option<BgState>>,
    /// Test-Haken im Thread vor dem Sperren
    #[cfg(test)]
    before_lock: RefCell<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests: statt `UI_LATE`
    #[cfg(test)]
    ui_late: Cell<Option<Duration>>,
}

impl Slot {
    /// Läuft ein Vorgang oder ist sein Ergebnis noch nicht abgeholt?
    pub(super) fn active(&self) -> bool {
        self.now.borrow().is_some() || self.wanted.borrow().is_some() || self.late.borrow().is_some()
    }

    /// Zwischen `open_bg` und `send_bg`?
    pub(super) fn in_change(&self) -> bool {
        matches!(self.now.borrow().as_ref(), Some(Bg { stage: Stage::Change(..), .. }))
    }

    #[cfg(test)]
    pub(super) fn set_before_lock(&self, f: Box<dyn FnOnce() + Send>) {
        *self.before_lock.borrow_mut() = Some(f);
    }

    fn ui_late(&self) -> Duration {
        #[cfg(test)]
        if let Some(d) = self.ui_late.get() {
            return d;
        }
        UI_LATE
    }
}

/// Entsperren nach einem Netzfehler nachholen, bis es gelingt, der Server ablehnt, `UNLOCK_FOR` um ist
/// oder der nächste Vorgang die Verbindung braucht (`Worker::stop`). Die Leitungen von vor dem Ausfall sind tot: wer die Verbindung danach
/// übernimmt, liefe damit bis zum Zeitlimit ins Leere.
fn unlock_later(r: &mut HttpRemote, order: &mpsc::Receiver<Order>) {
    r.forget_connections();
    let start = Instant::now();
    while start.elapsed() < UNLOCK_FOR {
        match order.recv_timeout(UNLOCK_EVERY) {
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            // Ein Abbrechen von vorher: der Versuch kommt dann gleich
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        match r.try_unlock() {
            Err(e) if e.kind.is_unreachable() => r.forget_connections(),
            _ => return,
        }
    }
}

/// Entsperren, nach einem Netzfehler später noch einmal.
fn release(r: &mut HttpRemote, order: &mpsc::Receiver<Order>) {
    if r.try_unlock().is_err_and(|e| e.kind.is_unreachable()) {
        unlock_later(r, order);
    }
}

/// Der Thread: Schritt 1 und 3.
fn run(mut r: HttpRemote, place: Place, since: &str, say: &dyn Fn(Say) -> bool, order: &mpsc::Receiver<Order>, abort: &AtomicBool) -> HttpRemote {
    let start = Instant::now();
    loop {
        if abort.load(Ordering::Relaxed) {
            return r;
        }
        match r.try_lock() {
            Ok(None) => break,
            Ok(Some(holder)) if start.elapsed() > Duration::from_secs(LOCK_WAIT_SECS) => {
                say(Say::Done(Err((busy_text(&holder).into(), None))));
                return r;
            }
            Ok(Some(holder)) => {
                say(Say::Holder(holder));
                if matches!(order.recv_timeout(Duration::from_millis(250)), Err(mpsc::RecvTimeoutError::Disconnected)) {
                    return r;
                }
            }
            Err(e) => {
                let net = e.kind.is_unreachable();
                say(Say::Done(Err((e, None))));
                if net {
                    // Vielleicht ging nur die Antwort verloren und der Server hat gesperrt
                    unlock_later(&mut r, order);
                }
                return r;
            }
        }
    }
    // Ab hier gesperrt: jeder Weg hinaus entsperrt
    let newest = |r: &mut HttpRemote, since: &str| -> Result<Newer, Fault> {
        if r.revision()? == since {
            return Ok(None);
        }
        let (tmp, rev) = place.fetch(r)?;
        Ok(Some((Temp(tmp), rev)))
    };
    let fail = |r: &mut HttpRemote, e: Fault, newer: Newer| {
        let net = e.kind.is_unreachable();
        if !net {
            let _ = r.unlock();
        }
        say(Say::Done(Err((e, newer))));
        if net {
            unlock_later(r, order);
        }
    };
    let fetched = match newest(&mut r, since) {
        Ok(n) => n,
        Err(e) => {
            fail(&mut r, e, None);
            return r;
        }
    };
    if abort.load(Ordering::Relaxed) || !say(Say::Open(fetched, Instant::now())) {
        release(&mut r, order);
        return r;
    }
    let Ok(Order::Upload(o)) = order.recv_timeout(UI_WAIT) else {
        release(&mut r, order);
        return r;
    };
    #[cfg(test)]
    if let Some(h) = o.hook {
        h();
    }
    match r.upload(&o.up.0, &o.rev, &o.base) {
        Ok(()) => {
            let net = r.try_unlock().is_err_and(|e| e.kind.is_unreachable());
            say(Say::Done(Ok(())));
            if net {
                unlock_later(&mut r, order);
            }
        }
        Err(e) if e.kind.is_unreachable() => fail(&mut r, e, None),
        Err(e) => {
            // Hat inzwischen ein anderer PC hochgeladen: dessen Stand mitbringen
            let newer = newest(&mut r, &o.base).ok().flatten();
            fail(&mut r, e, newer);
        }
    }
    r
}

impl RemoteStore {
    /// Verbindung aus einem beendeten Thread zurücknehmen (ohne Server eine neue beim nächsten Mal).
    fn take_back(&self, t: JoinHandle<HttpRemote>) {
        if let Ok(r) = t.join() {
            self.keep_conn(r);
        }
    }

    /// Vorgang vor dem Hochladen aufgeben: der Thread entsperrt noch.
    fn retire(&self, w: Worker) {
        w.abort.store(true, Ordering::Relaxed);
        let _ = w.tx.send(Order::Cancel);
        *self.bg.tail.borrow_mut() = Some(Tail::Running(w));
    }

    /// Thread des vorigen Vorgangs beendet? Dann ist er abgeholt. `wake`: nicht weiter entsperren.
    fn tail_done(&self, wake: bool) -> bool {
        let mut tail = self.bg.tail.borrow_mut();
        let t = match tail.take() {
            None => return true,
            Some(Tail::Running(w)) if wake => Tail::Stopped(w.stop()),
            Some(t) => t,
        };
        let done = match &t {
            Tail::Running(w) => w.thread.is_finished(),
            Tail::Stopped(h) => h.is_finished(),
        };
        if !done {
            *tail = Some(t);
            return false;
        }
        drop(tail);
        self.take_back(match t {
            Tail::Running(w) => w.stop(),
            Tail::Stopped(h) => h,
        });
        true
    }

    /// Den Thread des vorigen Vorgangs beenden und darauf warten.
    fn join_tail(&self) {
        let t = self.bg.tail.borrow_mut().take();
        match t {
            None => {}
            Some(Tail::Running(w)) => self.take_back(w.stop()),
            Some(Tail::Stopped(h)) => self.take_back(h),
        }
    }

    pub(super) fn start_bg(&self, ctx: &egui::Context) {
        if self.bg.active() {
            return;
        }
        if self.offline.get() {
            *self.bg.late.borrow_mut() = Some(BgState::Done(Err(Kind::ReadOnly.into())));
            return;
        }
        if !self.tail_done(true) {
            *self.bg.wanted.borrow_mut() = Some(ctx.clone());
            return;
        }
        let r = self.remote.borrow_mut().take().unwrap_or_else(|| self.new_conn());
        let (say_tx, rx) = mpsc::channel();
        let (tx, order) = mpsc::channel();
        let abort = Arc::new(AtomicBool::new(false));
        let (place, since) = (self.place.clone(), self.revision.borrow().clone());
        let (ctx, stop) = (ctx.clone(), abort.clone());
        #[cfg(test)]
        let hook = self.bg.before_lock.borrow_mut().take();
        let spawned = std::thread::Builder::new().name("rdpm-speichern".into()).spawn(move || {
            #[cfg(test)]
            if let Some(h) = hook {
                h();
            }
            let say = |s: Say| {
                let ok = say_tx.send(s).is_ok();
                ctx.request_repaint();
                ok
            };
            run(r, place, &since, &say, &order, &stop)
        });
        match spawned {
            Ok(thread) => *self.bg.now.borrow_mut() = Some(Bg { rx, stage: Stage::Opening(None), worker: Worker { tx, abort, thread } }),
            Err(e) => *self.bg.late.borrow_mut() = Some(BgState::Done(Err(e.to_string().into()))),
        }
    }

    pub(super) fn state_bg(&self) -> BgState {
        if let Some(s) = self.bg.late.borrow_mut().take() {
            return s;
        }
        let wanted = self.bg.wanted.borrow_mut().take();
        if let Some(ctx) = wanted {
            if self.tail_done(true) {
                self.start_bg(&ctx);
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
                *self.bg.wanted.borrow_mut() = Some(ctx);
            }
            return BgState::Waiting(None);
        }
        // Holt einen fertigen Thread nebenbei ab
        self.tail_done(false);
        loop {
            let mut now = self.bg.now.borrow_mut();
            let Some(bg) = now.as_mut() else { return BgState::Idle };
            match bg.rx.try_recv() {
                Ok(Say::Holder(h)) => bg.stage = Stage::Opening(Some(h)),
                Ok(Say::Open(newer, at)) => bg.stage = Stage::Open(newer, at),
                Ok(Say::Done(res)) => {
                    drop(now);
                    return BgState::Done(self.finish_bg(res));
                }
                Err(TryRecvError::Empty) => {
                    return match &bg.stage {
                        Stage::Opening(h) => BgState::Waiting(h.clone()),
                        Stage::Open(_, at) if at.elapsed() > self.bg.ui_late() => {
                            drop(now);
                            self.cancel_bg();
                            BgState::Restart
                        }
                        Stage::Open(..) => BgState::Ready,
                        Stage::Change(..) | Stage::Sending(..) => BgState::Sending,
                    };
                }
                Err(TryRecvError::Disconnected) => {
                    // Ohne Ergebnis beendet: vor der Änderung hat der Thread nur zu lange gewartet
                    let open = matches!(bg.stage, Stage::Open(..));
                    drop(now);
                    if open {
                        self.cancel_bg();
                        return BgState::Restart;
                    }
                    return BgState::Done(self.finish_bg(Err((lost_text(), None))));
                }
            }
        }
    }

    /// Schritt 3 im UI-Thread, oder das Ende von Schritt 1.
    fn finish_bg(&self, res: Result<(), (Fault, Newer)>) -> Result<(), Fault> {
        let Some(Bg { stage, worker, .. }) = self.bg.now.borrow_mut().take() else { return Ok(()) };
        let out = match (res, stage) {
            (Ok(()), Stage::Sending(_, _, rev)) => {
                self.place.remember(self.inner.db(), &rev);
                *self.revision.borrow_mut() = rev;
                Ok(())
            }
            (Err((err, newer)), Stage::Sending(open, _, _)) => Err(self.undo_change(&open.before, &open.rev, err, || match newer {
                Some((tmp, rev)) => Ok(self.take_over(&tmp.0, &rev)?),
                None => Ok(()),
            })),
            (Err((err, _)), _) => Err(self.net_failed(err)),
            (Ok(()), _) => Ok(()),
        };
        // Danach: `net_failed` kann auf nur lesend gestellt haben
        *self.bg.tail.borrow_mut() = Some(Tail::Running(worker));
        out
    }

    /// Schritt 2, erster Teil. Bei einem Fehler ist der Vorgang zu Ende.
    pub(super) fn open_bg(&self) -> Result<(), Fault> {
        let Some(bg) = self.bg.now.borrow_mut().take() else { return Err(lost_text()) };
        let Bg { rx, stage, worker } = bg;
        let Stage::Open(newer, _) = stage else {
            *self.bg.now.borrow_mut() = Some(Bg { rx, stage, worker });
            return Err(lost_text());
        };
        let before = Temp(self.place.temp());
        let opened = (|| {
            if let Some((tmp, rev)) = newer {
                self.take_over(&tmp.0, &rev)?;
            }
            let open = self.prepare_change(before.0.clone())?;
            if let Err(e) = self.inner.db().begin_group() {
                self.place.remember(self.inner.db(), &open.rev);
                return Err(e);
            }
            Ok(open)
        })();
        match opened {
            Ok(open) => {
                *self.bg.now.borrow_mut() = Some(Bg { rx, stage: Stage::Change(open, before), worker });
                Ok(())
            }
            Err(e) => {
                self.retire(worker);
                Err(e)
            }
        }
    }

    /// Schritt 2, zweiter Teil.
    pub(super) fn send_bg(&self, commit: bool) -> Result<bool, Fault> {
        let Some(bg) = self.bg.now.borrow_mut().take() else { return Err(lost_text()) };
        let Bg { rx, stage, worker } = bg;
        let Stage::Change(open, before) = stage else {
            *self.bg.now.borrow_mut() = Some(Bg { rx, stage, worker });
            return Err(lost_text());
        };
        let rev = uuid::Uuid::new_v4().to_string();
        let ended = self.inner.db().end_group(commit);
        let sent = ended.and_then(|_| {
            if self.written_mark()? == open.mark {
                return Ok(false);
            }
            let up = Temp(self.place.temp());
            FileOps::vacuum_into(&self.inner, &up.0)?;
            let order = Upload {
                up,
                rev: rev.clone(),
                base: open.rev.clone(),
                #[cfg(test)]
                hook: self.before_upload.borrow_mut().take(),
            };
            worker.tx.send(Order::Upload(order)).map(|_| true).map_err(|_| lost_text())
        });
        match sent {
            Ok(true) => {
                *self.bg.now.borrow_mut() = Some(Bg { rx, stage: Stage::Sending(open, before, rev), worker });
                Ok(true)
            }
            Ok(false) => {
                self.place.remember(self.inner.db(), &open.rev);
                self.retire(worker);
                Ok(false)
            }
            Err(e) => {
                let e = self.undo_change(&open.before, &open.rev, e, || Ok(()));
                self.retire(worker);
                Err(e)
            }
        }
    }

    pub(super) fn cancel_bg(&self) {
        self.bg.wanted.borrow_mut().take();
        if *self.bg.late.borrow() == Some(BgState::Restart) {
            self.bg.late.borrow_mut().take();
        }
        let mut now = self.bg.now.borrow_mut();
        if matches!(now.as_ref(), Some(Bg { stage: Stage::Opening(_) | Stage::Open(..), .. })) {
            if let Some(bg) = now.take() {
                self.retire(bg.worker);
            }
        }
    }

    /// Vor einer wartenden Änderung: was noch nicht geändert hat, bricht ab und beginnt danach neu,
    /// was hochlädt, kommt zu Ende. `bg_state` meldet es im nächsten Bild.
    pub(super) fn quiet(&self) {
        let sending = matches!(self.bg.now.borrow().as_ref(), Some(Bg { stage: Stage::Sending(..), .. }));
        if sending {
            let res = self.wait_done(None);
            *self.bg.late.borrow_mut() = res.map(BgState::Done);
        } else if self.bg.now.borrow().is_some() || self.bg.wanted.borrow().is_some() {
            self.cancel_bg();
            *self.bg.late.borrow_mut() = Some(BgState::Restart);
        }
        self.join_tail();
    }

    /// Wartet auf das Ende des Hochladens, höchstens bis `until`.
    fn wait_done(&self, until: Option<Instant>) -> Option<Result<(), Fault>> {
        loop {
            let said = {
                let now = self.bg.now.borrow();
                let rx = &now.as_ref()?.rx;
                match until {
                    None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                    Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
                }
            };
            match said {
                Ok(Say::Done(res)) => return Some(self.finish_bg(res)),
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => return None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Some(self.finish_bg(Err((lost_text(), None)))),
            }
        }
    }

    pub(super) fn drain_bg(&self, max: Duration) -> Option<Result<(), Fault>> {
        let until = Instant::now() + max;
        let late = self.bg.late.borrow_mut().take();
        if let Some(BgState::Done(r)) = late {
            return Some(r);
        }
        self.cancel_bg();
        let res = self.wait_done(Some(until));
        // Der Thread entsperrt noch
        while Instant::now() < until && !self.tail_done(true) {
            std::thread::sleep(Duration::from_millis(20));
        }
        res
    }
}

/// Ein Vorgang ist ohne Ergebnis verschwunden (sollte nicht vorkommen).
fn lost_text() -> Fault {
    t("Das Speichern wurde unterbrochen. Bitte noch einmal versuchen.", "Saving was interrupted. Please try again.").into()
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    type Gate = (mpsc::Sender<()>, Box<dyn FnOnce() + Send>);

    /// Haken, der wartet, bis der Sender etwas schickt oder wegfällt.
    fn gate() -> Gate {
        let (tx, rx) = mpsc::channel::<()>();
        (tx, Box::new(move || {
            let _ = rx.recv_timeout(Duration::from_secs(20));
        }))
    }

    /// Fragt, bis `want` zutrifft.
    fn until(s: &RemoteStore, want: impl Fn(&BgState) -> bool) -> BgState {
        let t0 = Instant::now();
        loop {
            let st = s.bg_state();
            if want(&st) {
                return st;
            }
            assert!(!matches!(st, BgState::Done(_) | BgState::Idle | BgState::Restart), "{st:?}");
            assert!(t0.elapsed() < Duration::from_secs(20), "hängt: {st:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn ready(s: &RemoteStore) {
        s.bg_start(&egui::Context::default());
        until(s, |x| *x == BgState::Ready);
    }

    fn done(s: &RemoteStore) -> Result<(), Fault> {
        match until(s, |x| matches!(x, BgState::Done(_))) {
            BgState::Done(r) => r,
            _ => unreachable!(),
        }
    }

    fn change(s: &RemoteStore, name: &str) {
        s.bg_open().unwrap();
        s.save_connection(&conn(name)).unwrap();
        assert!(s.bg_send(true).unwrap());
    }

    fn tail_ends(s: &RemoteStore) {
        let t0 = Instant::now();
        while !s.tail_done(false) {
            assert!(t0.elapsed() < Duration::from_secs(20), "Thread hängt");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Kann ein anderes Konto jetzt sperren?
    fn free_for_others(e: &Env) -> bool {
        let mut r = other_account(e);
        let free = r.try_lock().unwrap().is_none();
        let _ = r.unlock();
        free
    }

    /// Verbindung eines zweiten Kontos, beim ersten Mal angelegt.
    fn other_account(e: &Env) -> HttpRemote {
        let connect = || HttpRemote::connect(e.target.clone(), &e.pinned, "max", Secret::Login(login("start-pw-1")), &OtpInput::default());
        if let Ok((r, ..)) = connect() {
            return r;
        }
        // Sperrt und entsperrt als `admin`: vor dem Vorgang aufrufen, um den es geht
        FileOps::add_user(&e.online(&e.dir.join("pc-konto")), "max", "Max", Role::Editor, Required::default(), "start-pw-1").unwrap();
        connect().unwrap().0
    }

    /// Kein Schritt im UI-Thread wartet, auch wenn der Server hängt.
    #[test]
    fn bg_saves_without_blocking() {
        let e = Env::new("bg-frei");
        let a = e.online(&e.a);
        let (go, hook) = gate();
        *a.bg.before_lock.borrow_mut() = Some(hook);
        let (go2, hook2) = gate();
        *a.before_upload.borrow_mut() = Some(hook2);
        let quick = |what: &str, t0: Instant| assert!(t0.elapsed() < Duration::from_millis(500), "{what}: {:?}", t0.elapsed());
        let t0 = Instant::now();
        a.bg_start(&egui::Context::default());
        assert_eq!(a.bg_state(), BgState::Waiting(None));
        quick("Beginn", t0);
        let _ = go.send(());
        until(&a, |x| *x == BgState::Ready);
        let t0 = Instant::now();
        change(&a, "Eins");
        assert_eq!(a.bg_state(), BgState::Sending);
        assert_eq!(names(&a), ["Eins"], "schon zu sehen");
        assert_eq!(a.poll(&egui::Context::default(), true), Poll::Nothing);
        assert!(!a.busy(), "während eines Vorgangs keine Abfrage");
        quick("Ändern", t0);
        let _ = go2.send(());
        done(&a).unwrap();
        assert_eq!(a.bg_state(), BgState::Idle);
        tail_ends(&a);
        assert_eq!(e.server_names(), ["Eins"]);
        assert_no_temp(&e.a);
        a.verify_audit().unwrap();
        // Danach geht es normal weiter, auch wartend
        a.save_connection(&conn("Zwei")).unwrap();
        assert_eq!(e.server_names(), ["Eins", "Zwei"]);
    }

    #[test]
    fn bg_takes_foreign_state_first() {
        let e = Env::new("bg-fremd");
        let (a, b) = (e.online(&e.a), e.online(&e.b));
        // Ab dem Laden der Ordner zählt, was andere ändern
        assert_eq!(a.load_folders().len(), 1);
        b.save_connection(&conn("Von B")).unwrap();
        ready(&a);
        a.bg_open().unwrap();
        assert!(a.changed_elsewhere());
        assert_eq!(names(&a), ["Von B"]);
        a.save_connection(&conn("Von A")).unwrap();
        assert!(a.bg_send(true).unwrap());
        done(&a).unwrap();
        tail_ends(&a);
        assert_eq!(e.server_names(), ["Von A", "Von B"]);
    }

    /// Ohne Änderung und mit `commit = false` bleibt alles wie es war, ohne Upload.
    #[test]
    fn bg_without_change_uploads_nothing() {
        let e = Env::new("bg-nichts");
        let a = e.online(&e.a);
        let rev = a.revision.borrow().clone();
        ready(&a);
        a.bg_open().unwrap();
        assert!(!a.bg_send(true).unwrap());
        tail_ends(&a);
        ready(&a);
        a.bg_open().unwrap();
        a.save_connection(&conn("Doch nicht")).unwrap();
        assert!(!a.bg_send(false).unwrap());
        assert!(names(&a).is_empty());
        tail_ends(&a);
        assert_eq!(*a.revision.borrow(), rev);
        assert_eq!(read_stand(&a.place.stand()).unwrap().revision, rev, "nach dem Vergessen wieder gemerkt");
        assert!(free_for_others(&e));
        assert_no_temp(&e.a);
    }

    #[test]
    fn bg_offline_in_each_step() {
        for step in 0..3 {
            short_limits();
            let mut e = Env::new("bg-offline");
            let a = e.online(&e.a);
            a.save_connection(&conn("Bleibt")).unwrap();
            let err = match step {
                0 => {
                    e.stop();
                    a.remote.borrow_mut().take();
                    a.bg_start(&egui::Context::default());
                    done(&a).unwrap_err()
                }
                1 => {
                    ready(&a);
                    e.stop();
                    change(&a, "Weg");
                    done(&a).unwrap_err()
                }
                _ => {
                    ready(&a);
                    let h = e.handle.take().unwrap();
                    *a.before_upload.borrow_mut() = Some(Box::new(move || h.stop()));
                    change(&a, "Weg");
                    done(&a).unwrap_err()
                }
            };
            assert!(err.kind.is_unreachable(), "{step}: {err}");
            assert!(a.offline(), "{step}");
            assert_eq!(names(&a), ["Bleibt"], "{step}");
            assert_eq!(a.poll(&egui::Context::default(), false), Poll::WentOffline, "{step}");
            a.bg_start(&egui::Context::default());
            assert_eq!(done(&a).unwrap_err(), Kind::ReadOnly, "{step}: gleich abgelehnt");
            a.join_tail();
            assert_no_temp(&e.a);
        }
    }

    #[test]
    fn bg_waits_for_other_account() {
        let e = Env::new("bg-warten");
        let a = e.online(&e.a);
        let mut max = other_account(&e);
        assert!(max.try_lock().unwrap().is_none());
        a.bg_start(&egui::Context::default());
        until(&a, |x| *x == BgState::Waiting(Some("max".into())));
        max.unlock().unwrap();
        until(&a, |x| *x == BgState::Ready);
        change(&a, "Eins");
        done(&a).unwrap();
    }

    /// Abbrechen gibt die Sperre frei, und ein sofort neu begonnener Vorgang verliert seine nicht an
    /// den alten Thread.
    #[test]
    fn bg_cancel_and_start_again() {
        let e = Env::new("bg-abbruch");
        let a = e.online(&e.a);
        ready(&a);
        a.bg_cancel();
        assert_eq!(a.bg_state(), BgState::Idle);
        tail_ends(&a);
        assert!(free_for_others(&e));
        let (go, hook) = gate();
        *a.bg.before_lock.borrow_mut() = Some(hook);
        a.bg_start(&egui::Context::default());
        a.bg_cancel();
        a.bg_start(&egui::Context::default());
        assert_eq!(a.bg_state(), BgState::Waiting(None));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(a.bg_state(), BgState::Waiting(None), "wartet auf den alten Thread");
        let _ = go.send(());
        until(&a, |x| *x == BgState::Ready);
        change(&a, "Eins");
        done(&a).unwrap();
        tail_ends(&a);
        assert_eq!(e.server_names(), ["Eins"]);
    }

    #[test]
    fn bg_late_ui_restarts() {
        let e = Env::new("bg-spaet");
        let a = e.online(&e.a);
        a.bg.ui_late.set(Some(Duration::from_millis(50)));
        a.bg_start(&egui::Context::default());
        // Die Oberfläche hängt von Anfang an, etwa in einem Dateidialog: die Zeit zählt ab dem Thread
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(a.bg_state(), BgState::Restart);
        assert_eq!(a.bg_state(), BgState::Idle, "nur einmal");
        tail_ends(&a);
        assert!(free_for_others(&e));
    }

    /// Ein wartender Aufruf in jedem Schritt: beide Änderungen kommen an.
    #[test]
    fn bg_and_blocking_call() {
        let e = Env::new("bg-wartend");
        let a = e.online(&e.a);
        // Schritt 1
        ready(&a);
        a.save_connection(&conn("Direkt 1")).unwrap();
        assert_eq!(a.bg_state(), BgState::Restart);
        assert_eq!(a.bg_state(), BgState::Idle);
        // Schritt 3
        ready(&a);
        change(&a, "Hintergrund");
        a.save_connection(&conn("Direkt 2")).unwrap();
        assert_eq!(a.bg_state(), BgState::Done(Ok(())));
        // Ebenso ein gemeinsamer Vorgang
        ready(&a);
        change(&a, "Hintergrund 2");
        a.begin_group().unwrap();
        a.save_connection(&conn("Gruppe")).unwrap();
        a.end_group(true).unwrap();
        assert_eq!(a.bg_state(), BgState::Done(Ok(())));
        assert_eq!(e.server_names(), ["Direkt 1", "Direkt 2", "Gruppe", "Hintergrund", "Hintergrund 2"]);
        a.verify_audit().unwrap();
    }

    /// Server lehnt ab, weil inzwischen ein anderer PC desselben Kontos hochgeladen hat: die Änderung
    /// ist zurück, dessen Stand da.
    #[test]
    fn bg_conflict_brings_newer_state() {
        let e = Env::new("bg-konflikt");
        let (a, b) = (e.online(&e.a), e.online(&e.b));
        ready(&a);
        b.save_connection(&conn("Von B")).unwrap();
        change(&a, "Von A");
        let err = done(&a).unwrap_err();
        assert!(err == Kind::Changed || err.contains("Sperre"), "{err}");
        assert_eq!(names(&a), ["Von B"]);
        a.verify_audit().unwrap();
        assert_no_temp(&e.a);
    }

    /// Fällt das Netz nach dem Sperren aus, ist die Sperre bald nach dessen Rückkehr frei.
    #[test]
    fn bg_unlocks_after_network_failure() {
        short_limits();
        let e = Env::new("bg-netz");
        assert!(free_for_others(&e));
        let mut a = e.online(&e.a);
        let line = crate::server::remote::tests::Line::new(e.port);
        a.target = ServerTarget::parse(&format!("http://127.0.0.1:{}/db/team", line.port)).unwrap();
        a.remote.borrow_mut().take();
        ready(&a);
        line.cut(true);
        change(&a, "Weg");
        assert!(done(&a).is_err());
        assert!(!free_for_others(&e), "Sperre hält noch");
        line.cut(false);
        let t0 = Instant::now();
        while !free_for_others(&e) {
            assert!(t0.elapsed() < Duration::from_secs(15), "Sperre bleibt liegen");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Das Netz fällt erst nach dem Hochladen aus, oder beim Holen, und jemand bricht ab: die Sperre
    /// geht trotzdem auf, sobald es wieder da ist.
    #[test]
    fn bg_unlocks_after_cancel_and_late_failure() {
        short_limits();
        let e = Env::new("bg-netz2");
        assert!(free_for_others(&e));
        let mut a = e.online(&e.a);
        let line = crate::server::remote::tests::Line::new(e.port);
        a.target = ServerTarget::parse(&format!("http://127.0.0.1:{}/db/team", line.port)).unwrap();
        a.remote.borrow_mut().take();
        ready(&a);
        line.cut(true);
        a.bg_cancel();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!free_for_others(&e), "Sperre hält noch");
        line.cut(false);
        let t0 = Instant::now();
        while !free_for_others(&e) {
            assert!(t0.elapsed() < Duration::from_secs(15), "Sperre bleibt liegen");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Absturz während des Hochladens, nächster Start ohne Server: ist er wieder da, fällt die nie
    /// bestätigte Änderung weg, statt mit dem nächsten Speichern hochzugehen.
    #[test]
    fn crash_after_change_is_dropped() {
        short_limits();
        let mut e = Env::new("bg-absturz");
        let (a, kek) = e.online_kek(&e.a);
        a.save_connection(&conn("Bestätigt")).unwrap();
        ready(&a);
        a.bg_open().unwrap();
        a.save_connection(&conn("Nie angekommen")).unwrap();
        // Wie nach einem Absturz: die Änderung steht in der Cache-Kopie, gesendet ist nichts
        a.inner.db().end_group(true).unwrap();
        std::mem::forget(a.bg.now.borrow_mut().take());
        drop(a);
        e.stop();
        let Opened::Offline(a, _) = e.open(&e.a, Secret::Kek(kek)) else { panic!("nicht offline") };
        assert_eq!(names(&a), ["Bestätigt", "Nie angekommen"]);
        e.restart();
        let p = poll_now(&a);
        assert!(matches!(p, Poll::BackOnline | Poll::Changed), "{p:?}");
        assert_eq!(names(&a), ["Bestätigt"]);
        assert_eq!(e.server_names(), ["Bestätigt"]);
    }

    /// Beenden: ein laufendes Hochladen kommt noch an, ein hängendes hält nicht auf.
    #[test]
    fn bg_drain_waits_only_so_long() {
        let e = Env::new("bg-ende");
        let a = e.online(&e.a);
        ready(&a);
        change(&a, "Eins");
        assert_eq!(a.bg_drain(Duration::from_secs(10)), Some(Ok(())));
        ready(&a);
        let t0 = Instant::now();
        assert_eq!(a.bg_drain(Duration::from_secs(10)), None);
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert!(free_for_others(&e));
        let (go, hook) = gate();
        ready(&a);
        *a.before_upload.borrow_mut() = Some(hook);
        change(&a, "Zwei");
        let t0 = Instant::now();
        assert_eq!(a.bg_drain(Duration::from_millis(300)), None);
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
        drop(go);
    }
}
