//! Warteschlange der Oberfläche für das Speichern im Hintergrund (`server::remote::bg`). Eine
//! Datenbankdatei speichert sofort, am Server läuft ein Vorgang nach dem anderen in der Reihenfolge
//! der Klicks, jeder ein eigener Upload.
//!
//! Zwei Eingänge: `App::save_later` für Baum und Konto, `App::begin_saving` und `App::drive` für
//! Dialoge. Für beide gilt: die Änderung (`work`) läuft erst, wenn der Server die Sperre gegeben hat
//! und der neueste Stand geladen ist. Sie liest, was sie ändert, selbst frisch aus `App` und bekommt
//! nie eine Kopie vom Klick, sonst überschriebe sie, was ein anderer PC inzwischen gespeichert hat.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use crate::app::{App, DialogView};
use crate::fault::Fault;
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::store::BgState;

/// Ab hier zeigt die Oberfläche an, dass gespeichert wird; darunter flackerte es nur
pub const SHOW_AFTER: Duration = Duration::from_millis(250);
/// Beim Abmelden von Windows und bei "Trotzdem beenden" höchstens so lange warten
const HARD_WAIT: Duration = Duration::from_secs(3);
/// Lokale Einstellung je Datenbank: was beim letzten Beenden noch offen war
const UNFINISHED: &str = "UnfinishedSave";

type Work = Box<dyn FnOnce(&mut App) -> Result<(), Fault>>;
type Done = Box<dyn FnOnce(&mut App, Result<(), Fault>)>;

enum Job {
    Later(Work, Done),
    /// Der Dialog führt selbst aus (`App::drive`); lebt er noch?
    Dialog(Weak<()>),
}

struct Task {
    id: u64,
    /// Name für Meldungen, etwa "Server01"
    what: String,
    since: Instant,
    /// Ohne Klick: keine Anzeige, ein Fehler hält nichts auf
    quiet: bool,
    job: Job,
}

/// Was nach dem Speichern weitergeht (`App::when_saved`).
struct Then {
    go: Box<dyn FnOnce(&mut App)>,
    quit: bool,
}

#[derive(Default)]
pub struct Saves {
    queue: VecDeque<Task>,
    /// Der erste Vorgang der Schlange läuft (`RemoteOps::bg_start`), und lädt schon hoch
    running: bool,
    sent: bool,
    /// Der erste ist ein Dialog und jetzt mit seiner Änderung dran
    ready: bool,
    /// Wer gerade speichert, falls der erste darauf wartet
    holder: Option<String>,
    /// Ergebnisse für Dialoge
    results: HashMap<u64, Result<(), Fault>>,
    next: u64,
    then: Option<Then>,
    /// `settle_saves` läuft: Meldungen hierher, der Wechsel nimmt sonst jeden Dialog mit
    settling: bool,
    unseen: Vec<String>,
    /// Nacharbeit, die am Sperrbildschirm wartet: sie öffnet Dialoge und Meldungen. Der Name, wenn das
    /// Speichern gescheitert ist
    locked: Vec<(Option<String>, Box<dyn FnOnce(&mut App)>)>,
    /// Gescheitert, ohne dass es jemand gesehen hat (`note_unfinished`)
    failed: Vec<String>,
    /// Der offene Hinweis beim Warten (`WaitDlg`), mit "beendet danach"
    wait: Weak<Cell<bool>>,
    /// Alles gespeichert, das nächste Schließen fragt nicht noch einmal nach
    pub saved_for_quit: bool,
    /// Foto: ein Vorgang, der nie fertig wird
    demo: bool,
    /// Beenden, ohne auf den Server zu warten
    pub quit_anyway: bool,
}

/// Beleg eines Dialogs für sein Speichern. Fällt er mit dem Dialog weg, bricht ein wartender Vorgang
/// ab; einer, der schon hochlädt, läuft zu Ende.
pub struct Saving<T> {
    /// Vorgang, Lebenszeichen, Beginn
    ticket: Option<(u64, Rc<()>, Instant)>,
    out: Option<T>,
}

impl<T> Default for Saving<T> {
    fn default() -> Self {
        Saving { ticket: None, out: None }
    }
}

impl<T> Saving<T> {
    pub fn busy(&self) -> bool {
        self.ticket.is_some()
    }

    /// Dauert es lange genug, um es zu zeigen?
    pub fn shown(&self) -> bool {
        self.ticket.as_ref().is_some_and(|x| x.2.elapsed() >= SHOW_AFTER)
    }

    /// Felder eines Dialogs sperren, solange er speichert: sofort, ausgegraut erst nach `SHOW_AFTER`.
    pub fn lock_fields(&self, ui: &mut egui::Ui) {
        if !self.busy() {
            return;
        }
        let alpha = ui.visuals().disabled_alpha;
        if !self.shown() {
            ui.visuals_mut().disabled_alpha = 1.0;
        }
        ui.disable();
        ui.visuals_mut().disabled_alpha = alpha;
    }

    /// Beschriftung des Speichern-Knopfs
    pub fn label(&self) -> &'static str {
        if self.shown() {
            saving_label()
        } else {
            t("Speichern", "Save")
        }
    }
}

/// "Speichern fehlgeschlagen", dieselbe Überschrift für jeden Vorgang: gleiche Meldungen erscheinen
/// so nur einmal.
fn failed_title() -> &'static str {
    t("Speichern fehlgeschlagen", "Saving failed")
}

impl App {
    /// Läuft das Speichern hier im Hintergrund (Datenbank am Server, erreichbar)?
    fn saves_in_background(&self) -> bool {
        !self.in_group() && self.db.remote().is_some_and(|r| !r.offline())
    }

    /// Eine Änderung speichern, `done` bekommt das Ergebnis nach der Bestätigung. Bei einem Fehler
    /// ist die Ansicht schon neu geladen. Eine Datenbankdatei speichert sofort.
    pub fn save_later<T: 'static>(&mut self, what: &str, work: impl FnOnce(&mut App) -> Result<T, Fault> + 'static, done: impl FnOnce(&mut App, Result<T, Fault>) + 'static) {
        self.save_task(what, false, work, done);
    }

    /// Wie `save_later` für alles ohne Klick: keine Anzeige, hält weder Beenden noch Wechseln auf.
    pub fn save_quietly<T: 'static>(&mut self, work: impl FnOnce(&mut App) -> Result<T, Fault> + 'static, done: impl FnOnce(&mut App, Result<T, Fault>) + 'static) {
        self.save_task("", true, work, done);
    }

    fn save_task<T: 'static>(&mut self, what: &str, quiet: bool, work: impl FnOnce(&mut App) -> Result<T, Fault> + 'static, done: impl FnOnce(&mut App, Result<T, Fault>) + 'static) {
        if !self.saves_in_background() {
            let r = self.grouped(work);
            return done(self, r);
        }
        let out = Rc::new(RefCell::new(None));
        let put = out.clone();
        let work: Work = Box::new(move |app| work(app).map(|v| *put.borrow_mut() = Some(v)));
        let done: Done = Box::new(move |app, r| {
            let r = r.and_then(|()| out.borrow_mut().take().ok_or_else(|| "save_later".into()));
            done(app, r)
        });
        self.push_task(what, quiet, Job::Later(work, done));
    }

    fn push_task(&mut self, what: &str, quiet: bool, job: Job) -> u64 {
        self.saves.next += 1;
        let id = self.saves.next;
        self.saves.queue.push_back(Task { id, what: what.into(), since: Instant::now(), quiet, job });
        self.ctx.request_repaint();
        id
    }

    /// Speichern aus einem Dialog beginnen. Läuft es schon (Enter und Klick im selben Bild), passiert
    /// nichts. Danach in jedem Bild `drive`.
    pub fn begin_saving<T>(&mut self, s: &mut Saving<T>, what: &str) {
        if s.busy() {
            return;
        }
        let alive = Rc::new(());
        let id = if self.saves_in_background() { self.push_task(what, false, Job::Dialog(Rc::downgrade(&alive))) } else { 0 };
        s.ticket = Some((id, alive, Instant::now()));
    }

    /// Führt das Speichern eines Dialogs weiter und liefert genau einmal das Ergebnis, erst nach der
    /// Bestätigung. `work` läuft dabei höchstens einmal.
    pub fn drive<T>(&mut self, s: &mut Saving<T>, work: impl FnOnce(&mut App) -> Result<T, Fault>) -> Option<Result<T, Fault>> {
        let id = s.ticket.as_ref()?.0;
        if id == 0 {
            s.ticket = None;
            return Some(self.grouped(work));
        }
        if self.saves.ready && self.saves.queue.front().is_some_and(|x| x.id == id) {
            let out = &mut s.out;
            self.change_now(|app| work(app).map(|v| *out = Some(v)));
        }
        let r = self.saves.results.remove(&id)?;
        s.ticket = None;
        Some(r.and_then(|()| s.out.take().ok_or_else(|| "drive".into())))
    }

    /// `drive` für einen Dialog, der seinen Beleg selbst hält.
    pub fn drive_dialog<D, T>(&mut self, d: &mut D, saving: fn(&mut D) -> &mut Saving<T>, work: fn(&mut D, &mut App) -> Result<T, Fault>) -> Option<Result<T, Fault>> {
        let mut s = std::mem::take(saving(d));
        let r = self.drive(&mut s, |app| work(d, app));
        *saving(d) = s;
        r
    }

    /// Lädt die Änderung dieses Dialogs schon hoch? Dann lässt sie sich nicht mehr abbrechen.
    pub fn uploading<T>(&self, s: &Saving<T>) -> bool {
        self.saves.sent && s.ticket.as_ref().is_some_and(|x| self.saves.queue.front().is_some_and(|q| q.id == x.0))
    }

    /// Das Speichern eines Dialogs abbrechen. `false`: es lädt schon hoch, dann ist offen, ob der
    /// Server es hat, oder ist fertig: der Dialog macht mit `drive` weiter.
    pub fn cancel_saving<T>(&mut self, s: &mut Saving<T>) -> bool {
        let Some(id) = s.ticket.as_ref().map(|x| x.0) else { return true };
        // Auch, wenn das Ergebnis in diesem Bild kam: `drive` holt es gleich ab
        if self.uploading(s) || self.saves.results.contains_key(&id) {
            return false;
        }
        if let Some(i) = self.saves.queue.iter().position(|x| x.id == id) {
            self.drop_task(i);
        }
        s.ticket = None;
        s.out = None;
        true
    }

    /// Einen Vorgang aus der Schlange nehmen, der noch nichts geändert hat.
    fn drop_task(&mut self, i: usize) -> Option<Task> {
        if i == 0 && self.saves.running {
            if let Some(r) = self.db.remote() {
                r.bg_cancel();
            }
            self.saves.running = false;
            self.saves.holder = None;
        }
        if i == 0 {
            self.saves.ready = false;
        }
        let x = self.saves.queue.remove(i)?;
        if !x.quiet {
            // Beenden und Wechseln nur, wenn alles gespeichert ist
            self.saves.then = None;
        }
        Some(x)
    }

    /// Foto: zeigt das Speichern an, ohne zu speichern.
    pub fn demo_saving<T>(&mut self, holder: Option<&str>) -> Saving<T> {
        let alive = Rc::new(());
        let id = self.push_task("", false, Job::Dialog(Rc::downgrade(&alive)));
        let since = Instant::now().checked_sub(SHOW_AFTER).unwrap_or_else(Instant::now);
        self.saves.queue[0].since = since;
        self.saves.holder = holder.map(String::from);
        self.saves.demo = true;
        Saving { ticket: Some((id, alive, since)), out: None }
    }

    /// Einmal je Bild: die Schlange weiterführen, auch gesperrt und minimiert.
    pub fn pump_saves(&mut self) {
        if self.saves.demo {
            return;
        }
        if !self.locked && !self.saves.locked.is_empty() {
            for (_, f) in std::mem::take(&mut self.saves.locked) {
                f(self);
            }
        }
        for w in self.db.remote().map(|r| r.catch_up_due()).unwrap_or_default() {
            let w2 = w.clone();
            self.save_quietly(
                move |app| app.db.remote().map_or(Ok(Vec::new()), |r| r.catch_up(&w2)),
                move |app, r| {
                    if let Some(db) = app.db.remote() {
                        db.catch_up_done(w, r);
                    }
                },
            );
        }
        while self.step_saves() {}
        if !self.saves.queue.is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(100));
        } else if let Some(then) = self.saves.then.take() {
            (then.go)(self);
        }
    }

    /// Ein Schritt des ersten Vorgangs; `true`: gleich noch einmal.
    fn step_saves(&mut self) -> bool {
        let Some(front) = self.saves.queue.front() else { return false };
        let gone = matches!(&front.job, Job::Dialog(w) if w.strong_count() == 0);
        if gone && !self.saves.sent {
            // Der Dialog ist zu (automatisch gesperrt), geändert ist nichts
            if let Some(x) = self.drop_task(0) {
                self.log("Warning", &tf("Speichern abgebrochen, der Dialog wurde geschlossen: {}", "Saving cancelled, the dialog was closed: {}", &[&x.what]), "Remoteject.Save");
            }
            return true;
        }
        let Some(db) = self.db.remote() else {
            self.settle_saves();
            return false;
        };
        if !self.saves.running {
            db.bg_start(&self.ctx);
            self.saves.running = true;
        }
        self.saves.ready = false;
        match db.bg_state() {
            BgState::Idle => {
                self.saves.running = false;
                false
            }
            BgState::Waiting(holder) => {
                self.saves.holder = holder;
                false
            }
            BgState::Ready => {
                self.saves.holder = None;
                // Ein Dialog führt es in seinem nächsten Bild selbst aus
                let Some(Task { job: Job::Later(work, _), .. }) = self.saves.queue.front_mut() else {
                    self.saves.ready = true;
                    return false;
                };
                let work = std::mem::replace(work, Box::new(|_| Ok(())));
                self.change_now(work);
                true
            }
            BgState::Sending => false,
            BgState::Restart => {
                self.saves.running = false;
                true
            }
            BgState::Done(r) => {
                self.finish_front(r);
                true
            }
        }
    }

    /// Schritt 2: neuesten Stand übernehmen, `work` als ein Vorgang, abschicken.
    fn change_now(&mut self, work: impl FnOnce(&mut App) -> Result<(), Fault>) {
        self.saves.ready = false;
        if let Some(Err(e)) = self.db.remote().map(|r| r.bg_open()) {
            return self.finish_front(Err(e));
        }
        if self.db.changed_elsewhere() {
            self.reload_all();
        }
        let r = self.collect_group(work);
        match self.db.remote().map(|db| db.bg_send(r.is_ok())) {
            Some(Ok(true)) => {
                self.saves.sent = true;
                if self.db.changed_elsewhere() {
                    self.reload_all();
                }
            }
            Some(Err(e)) => self.finish_front(Err(r.err().unwrap_or(e))),
            _ => self.finish_front(r),
        }
    }

    /// Der erste Vorgang ist zu Ende.
    fn finish_front(&mut self, r: Result<(), Fault>) {
        self.saves.running = false;
        self.saves.sent = false;
        self.saves.holder = None;
        let Some(first) = self.saves.queue.pop_front() else { return };
        if r.is_err() || self.db.changed_elsewhere() {
            self.reload_all();
        }
        // Ohne Server scheitert auch alles, was noch wartet, mit derselben Meldung
        let rest = match &r {
            Err(e) if self.read_only() => std::mem::take(&mut self.saves.queue).into_iter().map(|x| (x, Err(e.clone()))).collect(),
            _ => Vec::new(),
        };
        for (x, r) in std::iter::once((first, r)).chain(rest) {
            let failed = r.is_err().then(|| x.what.clone()).filter(|_| !x.quiet);
            if r.is_err() && !x.quiet {
                // Beenden und Wechseln nur, wenn alles bestätigt ist
                self.saves.then = None;
            }
            match x.job {
                Job::Dialog(alive) if alive.strong_count() > 0 => {
                    self.saves.results.insert(x.id, r);
                }
                Job::Dialog(_) => {
                    if let Err(e) = r {
                        let text = if x.what.is_empty() { e.text } else { format!("{}:\n{e}", x.what) };
                        self.after_unlock_do(failed, move |app| {
                            app.save_failed(&text);
                        });
                    }
                }
                // Ohne Klick öffnet nichts, und ein Puffer muss auch gesperrt leer werden
                Job::Later(_, done) if x.quiet => done(self, r),
                Job::Later(_, done) => {
                    if let (true, Err(e)) = (self.locked, &r) {
                        self.log("Error", &format!("{}: {e}", x.what), "Remoteject.Save");
                    }
                    self.after_unlock_do(failed, move |app| done(app, r));
                }
            }
        }
        self.ctx.request_repaint();
    }

    /// Sofort, am Sperrbildschirm erst nach dem Entsperren. `failed`: Name, wenn das Speichern
    /// gescheitert ist.
    fn after_unlock_do(&mut self, failed: Option<String>, f: impl FnOnce(&mut App) + 'static) {
        if self.saves.settling {
            self.saves.failed.extend(failed);
            f(self);
        } else if self.locked {
            self.saves.locked.push((failed, Box::new(f)));
        } else {
            f(self);
        }
    }

    /// Die Datenbank wird gesperrt: ein wartender Wechsel gehört nicht über den Sperrbildschirm.
    pub(crate) fn saves_locked(&mut self) {
        if self.saves.then.as_ref().is_some_and(|x| !x.quit) {
            self.saves.then = None;
        }
    }

    /// Meldung zu einem gescheiterten Speichern, auch im Logbuch.
    pub fn save_failed(&mut self, e: &str) {
        self.log("Error", e, "Remoteject.Save");
        if self.saves.settling {
            self.saves.unseen.push(e.to_string());
        } else {
            self.error(failed_title(), e);
        }
    }

    /// Für `done`: der Wert, oder die Meldung ist gezeigt.
    pub fn saved_ok<T>(&mut self, r: Result<T, Fault>) -> Option<T> {
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                self.save_failed(&e);
                None
            }
        }
    }

    pub fn saving_busy(&self) -> bool {
        !self.saves.queue.is_empty()
    }

    /// Anzeige zum laufenden Speichern, ab `SHOW_AFTER`.
    pub fn saving_text(&self) -> Option<String> {
        let mut shown = self.saves.queue.iter().filter(|x| !x.quiet);
        let first = shown.next().filter(|x| x.since.elapsed() >= SHOW_AFTER)?;
        if let Some(h) = self.saves.holder.as_ref().filter(|_| self.saves.queue.front().is_some_and(|x| x.id == first.id)) {
            return Some(tf("Wartet, {} speichert gerade.", "Waiting, {} is saving right now.", &[h]));
        }
        Some(match shown.count() {
            0 => saving_label().into(),
            n => tf("Speichert ... (noch {})", "Saving ... ({} more)", &[&n.to_string()]),
        })
    }

    /// `then`, sobald alles gespeichert ist, sofort, wenn nichts läuft. Scheitert vorher etwas, was
    /// jemand angeklickt hat, entfällt es: die Datenbank bleibt offen und die Meldung steht da.
    pub fn when_saved(&mut self, quit: bool, then: impl FnOnce(&mut App) + 'static) {
        if !self.saving_busy() {
            return then(self);
        }
        self.saves.then = Some(Then { go: Box::new(then), quit });
        // Schon offen? Das Sperren nimmt ihn mit, das Warten geht weiter
        match self.saves.wait.upgrade() {
            Some(w) => w.set(quit),
            None => {
                let w = Rc::new(Cell::new(quit));
                self.saves.wait = Rc::downgrade(&w);
                self.open_dialog(Box::new(WaitDlg { since: Instant::now(), quit: w }));
            }
        }
    }

    /// Beenden, sobald alles gespeichert ist.
    pub fn quit_when_saved(&mut self) {
        self.when_saved(true, |app| {
            app.saves.saved_for_quit = true;
            app.quit_confirmed = true;
            app.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        });
    }

    /// Alles jetzt zu Ende bringen, wartend: die Datenbank wechselt oder schließt, ohne dass
    /// `when_saved` gefragt war (eine Anmeldung wurde fertig, der Stand ist nicht übernehmbar).
    /// Meldungen dazu zeigt erst `show_unseen`, nach dem Wechsel.
    pub(crate) fn settle_saves(&mut self) {
        if self.saves.queue.is_empty() && self.saves.locked.is_empty() {
            return;
        }
        self.saves.settling = true;
        for (failed, f) in std::mem::take(&mut self.saves.locked) {
            self.saves.failed.extend(failed);
            f(self);
        }
        if self.saves.sent {
            let r = self.db.remote().and_then(|r| r.bg_drain(crate::server::http::LIMITS.file * 2));
            self.finish_front(r.unwrap_or_else(|| Err(crate::fault::Kind::ReadOnly.into())));
        }
        self.saves.then = None;
        while !self.saves.queue.is_empty() {
            let Some(x) = self.drop_task(0) else { break };
            match x.job {
                Job::Later(work, done) => {
                    let r = self.grouped(work);
                    let failed = r.is_err().then(|| x.what.clone()).filter(|_| !x.quiet);
                    self.after_unlock_do(failed, move |app| done(app, r));
                }
                Job::Dialog(_) => self.log("Warning", &tf("Speichern abgebrochen, der Dialog wurde geschlossen: {}", "Saving cancelled, the dialog was closed: {}", &[&x.what]), "Remoteject.Save"),
            }
        }
        self.saves.results.clear();
        self.saves.settling = false;
    }

    pub(crate) fn show_unseen(&mut self) {
        self.saves.failed.clear();
        for e in std::mem::take(&mut self.saves.unseen) {
            self.error(failed_title(), &e);
        }
    }

    /// Beenden, ohne auf den Server zu warten (Abmelden von Windows, "Trotzdem beenden"): höchstens
    /// `HARD_WAIT`. `true`: alles gespeichert. Sonst steht für den nächsten Start da, was offen war.
    pub(crate) fn finish_hard(&mut self) -> bool {
        let Some(db) = self.db.remote() else { return true };
        let r = db.bg_drain(HARD_WAIT);
        self.saves.settling = true;
        if let (true, Some(r)) = (self.saves.sent, r) {
            // Entschieden: Nacharbeit wie immer, sonst gälte etwa ein bestätigter Wert als offen
            self.finish_front(r);
        }
        self.saves.settling = false;
        self.saves.sent = false;
        self.saves.running = false;
        let clean = self.saves.queue.is_empty();
        let open: Vec<String> = self.saves.queue.drain(..).filter(|x| !x.quiet).map(|x| x.what).collect();
        self.saves.failed.extend(open);
        self.note_unfinished();
        clean
    }

    /// Beim Beenden: was offen ist oder gescheitert, ohne dass es jemand gesehen hat, für den nächsten
    /// Start vermerken.
    pub(crate) fn note_unfinished(&mut self) {
        let mut names = std::mem::take(&mut self.saves.failed);
        names.extend(std::mem::take(&mut self.saves.locked).into_iter().filter_map(|x| x.0));
        let mut seen = std::collections::HashSet::new();
        names.retain(|n| seen.insert(n.clone()));
        if !names.is_empty() {
            self.db.set_setting(UNFINISHED, &names.join(", "));
        }
    }

    /// Nach der Anmeldung: was beim letzten Beenden offen geblieben war, einmal melden.
    pub(crate) fn report_unfinished(&mut self) {
        let Some(what) = self.db.get_setting(UNFINISHED).filter(|w| !w.is_empty()) else { return };
        self.db.set_setting(UNFINISHED, "");
        let text = tf(
            "Beim letzten Beenden wurde noch gespeichert ({}). Bitte prüfen, ob die Änderung da ist.",
            "Saving was still in progress when the program was last closed ({}). Please check whether the change is there.",
            &[&what],
        );
        self.log("Warning", &text, "Remoteject.Save");
        self.info(t("Speichern", "Save"), &text);
    }
}

pub fn saving_label() -> &'static str {
    t("Speichert ...", "Saving ...")
}

/// "Speichern" und "Abbrechen" eines Dialogs, für `footer_right`: geklickt?
pub fn save_buttons<T>(ui: &mut egui::Ui, app: &App, s: &Saving<T>) -> (bool, bool) {
    let r = crate::ui_util::button_group(ui, &[(&Glyph::Save, s.label(), !s.shown()), (&Glyph::Cancel, t("Abbrechen", "Cancel"), !(s.shown() && app.uploading(s)))]);
    (r[0].clicked(), r[1].clicked())
}

/// Links neben den Knöpfen: worauf das Speichern wartet, etwa auf ein anderes Konto.
pub fn save_note<T>(ui: &mut egui::Ui, app: &App, s: &Saving<T>) {
    if !s.shown() {
        return;
    }
    if let Some(text) = app.saving_text().filter(|x| x != saving_label()) {
        ui.add(egui::Label::new(egui::RichText::new(text).weak()).truncate());
    }
}

/// "Wird noch gespeichert ...", solange `App::when_saved` wartet.
struct WaitDlg {
    since: Instant,
    quit: Rc<Cell<bool>>,
}

impl DialogView for WaitDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let Some(then) = &app.saves.then else { return false };
        let quit = then.quit;
        if self.since.elapsed() < SHOW_AFTER {
            return true;
        }
        let (mut stop, mut now) = (false, false);
        crate::ui_util::titled(
            ctx,
            egui::Window::new("Remoteject").id(egui::Id::unique("saving-wait")).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0)).min_width(340.0),
            Glyph::Info,
            "Remoteject",
            None,
            |ui| {
                ui.label(egui::RichText::new(t("Wird noch gespeichert ...", "Still saving ...")).size(15.0).color(app.pal.label_blue));
                ui.add_space(4.0);
                ui.label(app.saving_text().filter(|_| app.saves.holder.is_some()).unwrap_or_else(|| t("Danach geht es von selbst weiter.", "It continues by itself afterwards.").into()));
                ui.add_space(10.0);
                ui.separator();
                crate::ui_util::footer_row(ui, |ui| {
                    stop = crate::ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), true).clicked();
                    if quit {
                        now = crate::ui_util::icon_button(ui, Glyph::Close, t("Trotzdem beenden", "Quit anyway"), true).clicked();
                    }
                });
            },
        );
        if stop {
            app.saves.then = None;
        }
        if now {
            app.saves.quit_anyway = true;
            if let Some(then) = app.saves.then.take() {
                (then.go)(app);
            }
        }
        app.saves.then.is_some()
    }

    fn asks_quit(&self) -> bool {
        self.quit.get()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::app::tests::{named, server_app, server_login};
    use crate::app::MsgBox;
    use crate::testutil::TestServer;
    use std::cell::Cell;
    use std::sync::mpsc;
    use std::sync::MutexGuard;

    /// Programm, angemeldet an einer Datenbank auf dem Testserver, nichts offen.
    pub(crate) fn online() -> (App, TestServer, MutexGuard<'static, ()>) {
        // Der Testserver lässt beim Anhalten Verbindungen offen, eine Anfrage hinge bis zum Zeitlimit
        let sec = Duration::from_secs;
        crate::server::http::set_test_limits(crate::server::http::Limits { connect: sec(1), api: sec(2), file: sec(3) });
        let (mut app, srv, g) = server_app(false);
        server_login(&mut app, 0, false);
        settle(&mut app);
        app.dialogs.clear();
        app.new_dialogs.clear();
        (app, srv, g)
    }

    /// Pumpt, bis `want` gilt (höchstens 20 s).
    pub(crate) fn pump_until(app: &mut App, want: impl Fn(&App) -> bool) {
        let t0 = Instant::now();
        loop {
            app.pump_saves();
            if want(app) {
                return;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "Schlange hängt");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(crate) use crate::testutil::settle;

    /// Hält den nächsten Vorgang an: vor dem Sperren oder vor dem Hochladen, bis der Sender wegfällt.
    pub(crate) fn hold(app: &App, upload: bool) -> mpsc::Sender<()> {
        let (tx, rx) = mpsc::channel::<()>();
        let f = Box::new(move || {
            let _ = rx.recv_timeout(Duration::from_secs(15));
        });
        let db = app.db.remote().unwrap();
        if upload {
            db.before_upload(f)
        } else {
            db.before_lock(f)
        }
        tx
    }

    pub(crate) fn messages(app: &mut App) -> Vec<String> {
        app.dialogs.iter_mut().chain(app.new_dialogs.iter_mut()).filter_map(|d| d.as_any().and_then(|a| a.downcast_mut::<MsgBox>()).map(|m| m.text.clone())).collect()
    }

    fn sent(app: &App) -> bool {
        app.saves.sent
    }

    fn add(app: &mut App, name: &'static str) {
        app.save_later(
            name,
            move |app| {
                app.save_conn(named(name));
                Ok(())
            },
            |app, r| {
                app.saved_ok(r);
            },
        );
    }

    fn conn_names(app: &App) -> Vec<String> {
        app.conns.iter().map(|c| c.name.clone()).collect()
    }

    /// Verbindungen, wie ein frischer Client sie vom Server bekommt.
    fn at_server(app: &mut App) -> Vec<String> {
        app.close_db();
        server_login(app, 0, false);
        let mut v = conn_names(app);
        v.sort();
        v
    }

    #[test]
    fn file_db_saves_at_once() {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("rdpm-saving-datei");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let seen = Rc::new(Cell::new(false));
        let s2 = seen.clone();
        app.save_later("Eins", |app| Ok(app.save_conn(named("Eins"))), move |_, r| s2.set(r == Ok(true)));
        assert!(seen.get() && !app.saving_busy());
        let mut s = Saving::default();
        app.begin_saving(&mut s, "Zwei");
        assert_eq!(app.drive(&mut s, |app| Ok(app.save_conn(named("Zwei")))), Some(Ok(true)));
        assert!(!s.busy() && app.drive(&mut s, |_| Ok(true)).is_none());
        assert_eq!(conn_names(&app), ["Eins", "Zwei"]);
        drop(app);
        drop(g);
    }

    /// Drei schnelle Klicks: das Fenster wartet nie, die Reihenfolge stimmt, jeder ist da.
    #[test]
    fn three_clicks_keep_order() {
        let (mut app, _srv, _g) = online();
        let go = hold(&app, false);
        let t0 = Instant::now();
        for n in ["Eins", "Zwei", "Drei"] {
            add(&mut app, n);
        }
        app.pump_saves();
        assert!(t0.elapsed() < Duration::from_millis(500), "{:?}", t0.elapsed());
        assert!(conn_names(&app).is_empty());
        assert_eq!(app.saving_text(), None, "erst ab 250 ms");
        std::thread::sleep(SHOW_AFTER);
        assert_eq!(app.saving_text().unwrap(), tf("Speichert ... (noch {})", "Saving ... ({} more)", &["2"]));
        drop(go);
        settle(&mut app);
        assert_eq!(conn_names(&app), ["Eins", "Zwei", "Drei"]);
        assert_eq!(app.saving_text(), None);
        assert_eq!(at_server(&mut app), ["Drei", "Eins", "Zwei"]);
        assert!(messages(&mut app).is_empty());
    }

    /// Favorit: sichtbar, sobald gesperrt ist; lehnt der Server ab, wieder weg, mit einer Meldung.
    #[test]
    fn favorite_failure_rolls_back_with_message() {
        let (mut app, mut srv, _g) = online();
        add(&mut app, "Eins");
        settle(&mut app);
        let id = app.conns[0].id.clone();
        let go = hold(&app, true);
        app.set_favorite(&id, true);
        pump_until(&mut app, sent);
        assert!(app.is_favorite(&id));
        drop(go);
        settle(&mut app);
        assert!(app.is_favorite(&id) && messages(&mut app).is_empty());
        app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
        app.set_favorite(&id, false);
        add(&mut app, "Wartet noch");
        settle(&mut app);
        assert!(app.is_favorite(&id), "zurückgenommen");
        assert!(app.read_only());
        let m = messages(&mut app);
        assert_eq!(m.len(), 1, "eine gemeinsame Meldung: {m:?}");
        assert!(m[0].starts_with(Fault::from(crate::fault::Kind::ReadOnly).as_str()));
        assert_eq!(conn_names(&app), ["Eins"]);
    }

    const KEY: &str = crate::dbreg::ACCOUNT_OPTION_KEYS[0];

    fn account_value(app: &App) -> Option<String> {
        app.prefs.options.as_ref().and_then(|m| m.get(KEY).cloned())
    }

    /// Während des Hochladens noch einmal geändert: der neue Wert gewinnt, auch wenn dazwischen ein
    /// wartender Aufruf kommt.
    #[test]
    fn account_setting_changed_during_upload_wins() {
        let (mut app, _srv, _g) = online();
        app.set_cfg(KEY, "A1");
        let go = hold(&app, true);
        app.flush_account_soon();
        pump_until(&mut app, sent);
        assert_eq!(app.saving_text(), None);
        app.set_cfg(KEY, "B2");
        drop(go);
        settle(&mut app);
        assert_eq!(app.cfg_str(KEY), "B2");
        assert_eq!(account_value(&app).as_deref(), Some("A1"));
        assert_eq!(app.account_pending.get(KEY).map(String::as_str), Some("B2"));
        // Ein wartender Aufruf überholt den Vorgang, danach schreibt dieser nichts Altes zurück
        let go = hold(&app, false);
        app.flush_account_soon();
        app.pump_saves();
        app.set_cfg(KEY, "C3");
        drop(go);
        app.flush_account();
        settle(&mut app);
        assert_eq!(account_value(&app).as_deref(), Some("C3"));
        assert_eq!(app.cfg_str(KEY), "C3");
        assert!(app.account_pending.is_empty());
    }

    #[test]
    fn account_setting_survives_failure() {
        let (mut app, mut srv, _g) = online();
        app.set_cfg(KEY, "A1");
        app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
        app.flush_account_soon();
        settle(&mut app);
        assert!(app.read_only());
        assert_eq!(app.cfg_str(KEY), "A1");
        assert!(messages(&mut app).is_empty(), "nur Statuszeile");
        srv.restart();
        app.close_db();
        server_login(&mut app, 0, false);
        settle(&mut app);
        assert_eq!(app.cfg_str(KEY), "A1");
        assert_eq!(account_value(&app).as_deref(), Some("A1"));
    }

    #[test]
    fn done_waits_while_locked() {
        let (mut app, _srv, _g) = online();
        let seen = Rc::new(Cell::new(false));
        let s2 = seen.clone();
        let go = hold(&app, true);
        app.save_later("Eins", |app| Ok(app.save_conn(named("Eins"))), move |_, r| s2.set(r.is_ok()));
        pump_until(&mut app, sent);
        app.lock();
        drop(go);
        settle(&mut app);
        assert!(!seen.get());
        let pw = crate::dbfile::file::Login { password: crate::testutil::PASSWORD.into(), keyfile: None, ..Default::default() };
        assert!(app.unlock(&pw));
        app.pump_saves();
        assert!(seen.get());
        assert_eq!(conn_names(&app), ["Eins"]);
    }

    /// Dialog: Ergebnis erst nach der Bestätigung, zweimal speichern ist ein Vorgang, Abbrechen nur
    /// vor der Änderung.
    #[test]
    fn dialog_saves_once_and_can_cancel() {
        let (mut app, _srv, _g) = online();
        let runs = Rc::new(Cell::new(0));
        let r2 = runs.clone();
        let work = move |app: &mut App| {
            r2.set(r2.get() + 1);
            Ok(app.save_conn(named("Dialog")))
        };
        let mut s = Saving::default();
        let go = hold(&app, false);
        app.begin_saving(&mut s, "Dialog");
        app.pump_saves();
        assert!(app.drive(&mut s, work.clone()).is_none());
        assert!(app.cancel_saving(&mut s) && !s.busy());
        drop(go);
        settle(&mut app);
        assert_eq!(runs.get(), 0);
        app.begin_saving(&mut s, "Dialog");
        app.begin_saving(&mut s, "Dialog");
        let go = hold(&app, true);
        let t0 = Instant::now();
        while !sent(&app) {
            app.pump_saves();
            assert!(app.drive(&mut s, work.clone()).is_none());
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.cancel_saving(&mut s) && s.busy(), "lädt schon hoch");
        drop(go);
        let mut r = None;
        while r.is_none() {
            app.pump_saves();
            r = app.drive(&mut s, work.clone());
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!((r, runs.get(), s.busy()), (Some(Ok(true)), 1, false));
        assert_eq!(at_server(&mut app), ["Dialog"]);
    }

    /// Bilder samt Schlange, bis `want` für die sichtbaren Bedienelemente gilt (höchstens 20 s).
    pub(crate) fn frames_until(app: &mut App, want: impl Fn(&App, &[(String, bool, egui::Rect)]) -> bool) {
        let t0 = Instant::now();
        loop {
            app.pump_saves();
            let seen = crate::app::tests::ui_frame(app, Vec::new());
            if want(app, &seen) {
                return;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "wartet vergeblich: {seen:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Der Weg jedes Dialogs über seine Knöpfe. `open`: ein Dialog mit einer Änderung, `there`: sie ist
    /// in der Ansicht, `closes`: er geht nach dem Speichern zu.
    pub(crate) fn dialog_flow(app: &mut App, srv: &mut TestServer, closes: bool, save: &str, open: impl Fn(&App) -> Box<dyn DialogView>, there: impl Fn(&App) -> bool) {
        let click = |app: &mut App, l: &str| {
            crate::app::tests::click_on(app, l, egui::PointerButton::Primary);
        };
        let has = |seen: &[(String, bool, egui::Rect)], l: &str| seen.iter().any(|x| x.0 == l);
        app.dialogs.clear();
        app.new_dialogs.clear();
        assert!(!there(app));
        app.open_dialog(open(app));
        // Der Server lässt warten: Felder zu, "Speichert ...", Abbrechen führt zurück zum Bearbeiten
        let go = hold(app, false);
        click(app, save);
        frames_until(app, |_, s| has(s, saving_label()));
        assert!(!there(app) && app.dialogs.len() == 1);
        click(app, t("Abbrechen", "Cancel"));
        frames_until(app, |a, s| has(s, save) && !a.saving_busy());
        drop(go);
        settle(app);
        assert!(!there(app) && app.dialogs.len() == 1, "nichts gespeichert, Eingaben noch da");
        // Der Server fällt beim Hochladen aus: Meldung, der Dialog bleibt mit seinen Eingaben
        app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
        click(app, save);
        frames_until(app, |a, _| !a.saving_busy() && a.read_only());
        crate::app::tests::ui_frame(app, Vec::new());
        assert!(!there(app), "zurückgenommen");
        assert!(!app.dialogs.is_empty());
        srv.restart();
        // Die erste Abfrage kann noch auf der alten, toten Verbindung laufen
        let t0 = Instant::now();
        while app.read_only() {
            assert!(t0.elapsed() < Duration::from_secs(20), "Server kommt nicht wieder");
            app.poll_remote(true);
            std::thread::sleep(Duration::from_millis(50));
        }
        // Nur die Meldung schließen, der Dialog darunter speichert jetzt
        app.dialogs.truncate(1);
        let before = app.saves.next;
        let go = hold(app, true);
        click(app, save);
        let again = crate::app::tests::ui_frame(app, Vec::new()).into_iter().map(|x| x.0).find(|l| l == save || l == saving_label()).unwrap();
        click(app, &again);
        frames_until(app, |a, _| sent(a));
        assert_eq!(app.dialogs.len(), 1, "offen bis zur Bestätigung");
        drop(go);
        frames_until(app, |a, _| !a.saving_busy());
        crate::app::tests::ui_frame(app, Vec::new());
        assert!(there(app), "{:?}", messages(app));
        assert_eq!(app.saves.next - before, 1, "zweimal geklickt, einmal gespeichert");
        assert_eq!(app.dialogs.len(), usize::from(!closes));
        assert!(messages(app).is_empty());
    }

    /// Dialog von außen geschlossen: wartet er noch, passiert nichts; lädt er schon hoch, kommt ein
    /// Fehler als Meldung.
    #[test]
    fn dialog_gone() {
        let (mut app, mut srv, _g) = online();
        let mut s: Saving<bool> = Saving::default();
        app.begin_saving(&mut s, "Weg");
        drop(s);
        settle(&mut app);
        assert!(conn_names(&app).is_empty() && app.status.contains("Weg"), "{}", app.status);
        let mut s = Saving::default();
        app.begin_saving(&mut s, "Halb");
        app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
        while !sent(&app) {
            app.pump_saves();
            assert!(app.drive(&mut s, |app| Ok(app.save_conn(named("Halb")))).is_none());
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(s);
        settle(&mut app);
        assert!(conn_names(&app).is_empty());
        assert!(messages(&mut app).iter().any(|m| m.contains("Halb")));
    }

    /// Schließen wartet; scheitert das Speichern, bleibt die Datenbank mit der Meldung offen.
    #[test]
    fn close_waits_and_stops_on_failure() {
        let (mut app, mut srv, _g) = online();
        let go = hold(&app, true);
        add(&mut app, "Eins");
        app.close_db_when_saved();
        pump_until(&mut app, sent);
        assert!(app.db_ready());
        drop(go);
        pump_until(&mut app, |a| a.no_db());
        server_login(&mut app, 0, false);
        settle(&mut app);
        assert_eq!(conn_names(&app), ["Eins"]);
        app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
        add(&mut app, "Zwei");
        app.close_db_when_saved();
        settle(&mut app);
        app.pump_saves();
        assert!(app.db_ready(), "bleibt offen");
        assert_eq!(messages(&mut app).len(), 1);
    }

    /// Ein Wechsel ohne vorherige Frage bringt alles in der richtigen Datenbank zu Ende.
    #[test]
    fn hard_switch_finishes_in_the_right_db() {
        let (mut app, _srv, _g) = online();
        let go = hold(&app, true);
        add(&mut app, "Eins");
        add(&mut app, "Zwei");
        pump_until(&mut app, sent);
        drop(go);
        app.close_db();
        assert!(app.no_db() && !app.saving_busy());
        server_login(&mut app, 0, false);
        assert_eq!(conn_names(&app), ["Eins", "Zwei"]);
    }

    #[test]
    fn quit_waits_then_closes() {
        let (mut app, _srv, _g) = online();
        let go = hold(&app, true);
        add(&mut app, "Eins");
        app.quit_when_saved();
        pump_until(&mut app, sent);
        assert!(!app.quit_confirmed && app.new_dialogs.iter().any(|d| d.asks_quit()));
        drop(go);
        settle(&mut app);
        assert!(app.quit_confirmed);
    }

    /// Trotzdem beenden: nach höchstens 3 s, der nächste Start sagt, was offen war.
    #[test]
    fn quit_anyway_leaves_note() {
        let (mut app, _srv, _g) = online();
        let go = hold(&app, true);
        add(&mut app, "Eins");
        add(&mut app, "Zwei");
        app.set_cfg(KEY, "A1");
        pump_until(&mut app, sent);
        app.saves.quit_anyway = true;
        let t0 = Instant::now();
        app.shutdown();
        assert!(t0.elapsed() < Duration::from_secs(6), "{:?}", t0.elapsed());
        assert!(!app.saving_busy());
        drop(go);
        app.close_db();
        server_login(&mut app, 0, false);
        let m = messages(&mut app);
        assert!(m.iter().any(|m| m.contains("Eins, Zwei")), "{m:?}");
        settle(&mut app);
        assert_eq!(account_value(&app).as_deref(), Some("A1"), "nachgereicht");
        app.close_db();
        server_login(&mut app, 0, false);
        assert!(!messages(&mut app).iter().any(|m| m.contains("Eins, Zwei")), "nur einmal");
    }

    /// Eine Sitzung endet während des Hochladens: ihre Nutzungsdaten bleiben lokal und halten nichts
    /// auf.
    #[test]
    fn usage_data_during_upload_stays_local() {
        let (mut app, _srv, _g) = online();
        add(&mut app, "Eins");
        settle(&mut app);
        let go = hold(&app, true);
        add(&mut app, "Zwei");
        pump_until(&mut app, sent);
        let mut c = app.conns[0].clone();
        c.con_time += 60;
        let t0 = Instant::now();
        assert!(app.save_conn(c));
        assert!(t0.elapsed() < Duration::from_millis(500));
        assert_eq!(app.db.remote().unwrap().bg_state(), BgState::Sending);
        drop(go);
        settle(&mut app);
        app.reload_all();
        assert_eq!(app.conns.iter().find(|c| c.name == "Eins").unwrap().con_time, 60);
    }
    /// Einstellung geändert, sofort gesperrt: der Puffer wird auch gesperrt leer, sonst hielte jedes
    /// Schließen das nächste Speichern an, ohne Ende.
    #[test]
    fn account_setting_saves_while_locked() {
        let (mut app, _srv, _g) = online();
        app.set_cfg(KEY, "A1");
        app.lock();
        app.flush_account_soon();
        app.quit_when_saved();
        settle(&mut app);
        assert!(app.quit_confirmed && app.account_pending.is_empty());
        app.flush_account_soon();
        assert!(!app.saving_busy());
    }

    /// Scheitert gesperrt etwas und das Programm endet, sagt es der nächste Start.
    #[test]
    fn failure_while_locked_is_reported() {
        for hard in [false, true] {
            let (mut app, mut srv, _g) = online();
            app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
            add(&mut app, "Eins");
            pump_until(&mut app, sent);
            app.lock();
            settle(&mut app);
            assert!(messages(&mut app).is_empty());
            app.saves.quit_anyway = hard;
            app.shutdown();
            assert_eq!(app.db.get_setting(UNFINISHED).as_deref(), Some("Eins"), "hart: {hard}");
        }
    }

    /// Beenden wartet auf einen Dialog, der wegfällt: seine Eingabe ist weg, also wird nicht beendet.
    /// Ein wartender Wechsel endet mit dem Sperren.
    #[test]
    fn dropped_dialog_stops_quitting() {
        let (mut app, _srv, _g) = online();
        let go = hold(&app, false);
        let mut s: Saving<bool> = Saving::default();
        app.begin_saving(&mut s, "Weg");
        app.quit_when_saved();
        app.pump_saves();
        drop(s);
        drop(go);
        settle(&mut app);
        app.pump_saves();
        assert!(!app.quit_confirmed);
        let go = hold(&app, true);
        add(&mut app, "Eins");
        app.close_db_when_saved();
        app.lock();
        drop(go);
        settle(&mut app);
        app.pump_saves();
        assert!(app.lock_screen_shown() && !app.no_db());
        // Nach dem Sperren ist der Hinweis weg, das nächste Beenden zeigt wieder einen
        let go = hold(&app, false);
        add(&mut app, "Zwei");
        app.quit_when_saved();
        assert!(app.new_dialogs.iter().any(|d| d.asks_quit()));
        drop(go);
        settle(&mut app);
    }

    /// Abbrechen in genau dem Bild, in dem das Ergebnis kam: es zählt.
    #[test]
    fn cancel_does_not_swallow_the_result() {
        let (mut app, _srv, _g) = online();
        let mut s = Saving::default();
        app.begin_saving(&mut s, "Fertig");
        let t0 = Instant::now();
        while !sent(&app) {
            app.pump_saves();
            assert!(app.drive(&mut s, |app| Ok(app.save_conn(named("Fertig")))).is_none());
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        settle(&mut app);
        assert!(!app.cancel_saving(&mut s));
        assert_eq!(app.drive(&mut s, |_| Ok(false)), Some(Ok(true)));
    }

    /// Ein älterer Wert wird bestätigt, nachdem der neuere schon gescheitert und vorgemerkt ist: der
    /// neuere bleibt vorgemerkt.
    #[test]
    fn older_success_keeps_newer_note() {
        let (mut app, mut srv, _g) = online();
        app.set_cfg(KEY, "A1");
        let go = hold(&app, true);
        app.flush_account_soon();
        pump_until(&mut app, sent);
        app.set_cfg(KEY, "B2");
        // Der wartende Aufruf bringt erst A1 zu Ende, dann fällt der Server aus
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(go);
        });
        app.db.remote().unwrap().before_upload(Box::new(srv.stopper()));
        app.flush_account();
        settle(&mut app);
        app.pump_saves();
        assert!(app.read_only());
        assert_eq!(app.cfg_str(KEY), "B2");
        srv.restart();
        app.close_db();
        server_login(&mut app, 0, false);
        assert_eq!(account_value(&app).as_deref(), Some("B2"));
    }
}
