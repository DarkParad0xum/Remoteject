//! Eine laufende Terminal-Sitzung ohne Oberfläche: das Programm (ssh) in der Pseudokonsole, seine
//! Ausgabe in `alacritty_terminal::Term`. Zeichnen und Tasten kommen von außen.
//!
//! Zwei Threads: einer liest Blöcke aus der Pseudokonsole, der andere füttert sie in `Term`, je Block
//! einmal unter der Sperre. Getrennt, weil eine synchronisierte Ausgabe (`CSI ? 2026 h`) nach einer
//! Frist auch dann enden muss, wenn nichts mehr kommt, und das Lesen selbst blockiert. Ein dritter
//! schreibt: Tasten, Eingefügtes und die Antworten des Terminals stehen in einer Warteschlange, damit
//! die Oberfläche nie auf eine volle Eingabeleitung wartet.

use super::pty::{self, Pty};
use super::transcript::{Recorder, Transcript};
use crate::i18n::{t, tf};
use crate::vnc::askpass::{self, Request};
use crate::vnc::ssh::{askpass_answerer, asks_for_key, own_exe, Desk, Job, Stored};
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::Config;
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use alacritty_terminal::Term;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// So viel wird auf einmal gelesen und unter einer Sperre verarbeitet
const BLOCK: usize = 64 * 1024;
/// Zeilen zum Zurückscrollen
const HISTORY: usize = 10_000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Was ssh für Fragen nach Kennwort und Passphrase braucht. Jede hinterlegte Antwort gilt einmal.
pub struct Askpass {
    /// Antwort auf die Kennwortfrage des Servers (leer: keine)
    pub password: Zeroizing<String>,
    /// Schlüsseldatei an `-i` (leer: keine) und die Antwort auf die Frage nach ihrer Passphrase
    pub key_file: String,
    pub passphrase: Zeroizing<String>,
    /// `key_file` ist eine Temp-Datei: so lange nach der beantworteten Frage nach ihrer Passphrase
    /// wird sie gelöscht
    pub forget_key: Option<Duration>,
    pub desk: Desk,
}

type Answers = Box<dyn FnMut(Request) -> Option<Zeroizing<String>> + Send>;

/// Löscht `key_file` `after` nach der ersten beantworteten Frage nach seiner Passphrase. ssh liest
/// die Datei nach der Antwort noch einmal zum Entschlüsseln, danach braucht es sie nicht mehr.
fn forget_key_after(mut answers: Answers, key_file: String, after: Duration) -> Answers {
    let mut done = false;
    Box::new(move |r: Request| {
        let asks = !done && asks_for_key(&key_file, &r.prompt);
        let answer = answers(r);
        if asks && answer.is_some() {
            done = true;
            let path = PathBuf::from(&key_file);
            let _ = std::thread::Builder::new().name("term-key-forget".into()).spawn(move || {
                std::thread::sleep(after);
                let _ = std::fs::remove_file(path);
            });
        }
        answer
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShellState {
    Running,
    /// Programm beendet und seine Ausgabe vollständig im Gitter
    Ended { code: u32 },
    Failed(String),
}

/// Wohin Eingaben gehen: in die Warteschlange des Schreib-Threads, ohne Programm (Demo, Tests)
/// in einen Puffer zum Nachsehen
#[derive(Clone)]
enum Out {
    Queue(mpsc::Sender<Vec<u8>>),
    Keep(Arc<Mutex<Vec<u8>>>),
}

impl Out {
    /// Wartet nie: die Warteschlange hat keine Grenze
    fn send(&self, bytes: Vec<u8>) {
        match self {
            Out::Queue(tx) => {
                // Weg ist der Empfänger nur, wenn die Sitzung schon zu Ende ist
                let _ = tx.send(bytes);
            }
            Out::Keep(kept) => lock(kept).extend_from_slice(&bytes),
        }
    }
}

/// Antworten des Terminals an das Programm (etwa auf die Frage nach der Cursorposition). Sie
/// entstehen unter der Sperre des Terminals und reihen sich hinter die Tasten davor.
#[derive(Clone)]
pub struct Events {
    out: Out,
}

impl Default for Events {
    fn default() -> Self {
        Events { out: Out::Keep(Default::default()) }
    }
}

impl EventListener for Events {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(text) = event {
            self.out.send(text.into_bytes());
        }
    }
}

/// Größe in Zeichen für `Term`
struct Size {
    cols: usize,
    rows: usize,
}

impl Size {
    fn new(cols: u16, rows: u16) -> Size {
        Size { cols: cols.max(2) as usize, rows: rows.max(1) as usize }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Vom Lese-Thread an den Verarbeiter. Ende der Ausgabe: der Sender fällt weg
type Chunk = Result<Vec<u8>, String>;

/// Das Programm hinter einer Sitzung
struct Process {
    pty: Arc<Pty>,
    job: Arc<Job>,
}

/// Eine laufende Sitzung. Fallen lassen beendet das Programm samt allem, was es gestartet hat.
pub struct Shell {
    term: Arc<FairMutex<Term<Events>>>,
    /// `None` bei der Demo
    process: Option<Process>,
    events: Events,
    changed: Arc<AtomicBool>,
    /// Gesetzt, wenn die Ausgabe zu Ende verarbeitet ist: `Err` bei einem Lesefehler
    end: Arc<Mutex<Option<Result<(), String>>>>,
    /// Beendet die Antworten auf Fragen von ssh
    quit: Arc<AtomicBool>,
}

impl Shell {
    /// Startet `exe` (ssh) mit `args` in einer Pseudokonsole von `size` (Spalten, Zeilen). Fragen
    /// nach Kennwort und Passphrase beantwortet `login`, Rückfragen gehen an dessen `desk`; `wake`
    /// weckt die Oberfläche bei neuer Ausgabe und bei Rückfragen. Dazu die Mitschrift (`None`:
    /// keine); sie ist fertig geschrieben und geschlossen, sobald [`Shell::state`] nicht mehr
    /// `Running` meldet.
    pub fn start(exe: &Path, args: Vec<String>, login: Askpass, size: (u16, u16), wake: fn(), transcript: Option<Transcript>) -> Result<Shell, String> {
        let record = transcript.map(Recorder::new);
        let failed = |e: std::io::Error| tf("Das Terminal lässt sich nicht starten: {}", "The terminal cannot be started: {}", &[&e.to_string()]);
        // ssh liest SSH_ASKPASS in der ANSI-Codepage und deutet es als UTF-8: deshalb ohne Pfad,
        // aus dem Ordner der exe (wie beim VNC-Tunnel)
        let own = own_exe().map_err(failed)?;
        let (Some(dir), Some(name)) = (own.parent(), own.file_name().and_then(|n| n.to_str()).filter(|n| n.is_ascii())) else {
            return Err(t("Für das Terminal darf der Dateiname der Remoteject.exe keine Umlaute oder Sonderzeichen enthalten.", "For the terminal the file name of Remoteject.exe must not contain special characters.").into());
        };
        let job = Arc::new(Job::new().map_err(failed)?);
        let (quit, ssh) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
        let stop = {
            let quit = quit.clone();
            move || quit.load(Ordering::SeqCst)
        };
        let stored = Stored { password: login.password, key_file: login.key_file.clone(), passphrase: login.passphrase };
        let mut answers: Answers = Box::new(askpass_answerer(stored, login.desk, wake, ssh.clone(), stop.clone()));
        if let (Some(after), false) = (login.forget_key, login.key_file.is_empty()) {
            answers = forget_key_after(answers, login.key_file, after);
        }
        let env = {
            let job = job.clone();
            askpass::serve(stop, move |pid| job.contains(pid), answers)?
        };
        let vars = [
            (askpass::ENV.to_string(), env),
            ("SSH_ASKPASS".to_string(), format!(".\\{name}")),
            ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
            // leer: entfernt
            ("SSH_ASKPASS_PROMPT".to_string(), String::new()),
        ];
        let abort = |e| {
            quit.store(true, Ordering::SeqCst);
            job.kill();
            failed(e)
        };
        let mut pty = pty::spawn(exe, &args, &vars, dir, size, &job).map_err(abort)?;
        ssh.store(pty.pid(), Ordering::SeqCst);
        let Some(reader) = pty.take_reader() else {
            return Err(abort(std::io::Error::other("pty")));
        };
        let pty = Arc::new(pty);
        let (to_pty, queue) = mpsc::channel::<Vec<u8>>();
        let events = Events { out: Out::Queue(to_pty) };
        let shell = Shell { term: new_term(size, events.clone()), process: Some(Process { pty: pty.clone(), job }), events, changed: Default::default(), end: Default::default(), quit };
        // Scheitert ein Thread, beendet `shell` beim Fallenlassen das Programm. Der Schreiber endet,
        // wenn Sitzung und Terminal weg sind (dann gibt es keinen Sender mehr).
        std::thread::Builder::new().name("term-write".into()).spawn(move || write(&pty, queue)).map_err(failed)?;
        let (tx, rx) = mpsc::sync_channel::<Chunk>(4);
        std::thread::Builder::new().name("term-read".into()).spawn(move || read(reader, tx)).map_err(failed)?;
        let pump = Pump { term: shell.term.clone(), changed: shell.changed.clone(), end: shell.end.clone(), quit: shell.quit.clone(), wake, record };
        std::thread::Builder::new().name("term-parse".into()).spawn(move || pump.run(rx)).map_err(failed)?;
        Ok(shell)
    }

    /// Sitzung ohne Programm, für Fotos und Tests: zeigt `output`, als hätte ein Programm es
    /// ausgegeben, und sammelt Eingaben, statt sie zu schicken ([`Shell::demo_input`]). Läuft, bis
    /// sie fallen gelassen wird.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn demo(size: (u16, u16), output: &[u8]) -> Shell {
        let events = Events::default();
        let shell = Shell { term: new_term(size, events.clone()), process: None, events, changed: Default::default(), end: Default::default(), quit: Default::default() };
        shell.feed_demo(output);
        shell
    }

    /// Weitere Ausgabe für die Demo, wie vom Programm (Antworten des Terminals landen bei den
    /// Eingaben). Mit Programm ohne Wirkung.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn feed_demo(&self, output: &[u8]) {
        if self.process.is_some() {
            return;
        }
        let mut parser: Processor<StdSyncHandler> = Processor::new();
        parser.advance(&mut *self.term.lock(), output);
        self.changed.store(true, Ordering::SeqCst);
    }

    /// Was seit dem letzten Abruf an die Demo geschickt wurde. Mit Programm immer leer.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn demo_input(&self) -> Vec<u8> {
        match &self.events.out {
            Out::Keep(kept) => std::mem::take(&mut *lock(kept)),
            Out::Queue(_) => Vec::new(),
        }
    }

    /// Das Terminal zum Zeichnen. Nur kurz halten: solange wartet die Ausgabe.
    pub fn term(&self) -> parking_lot::MutexGuard<'_, Term<Events>> {
        self.term.lock()
    }

    /// 0 bei der Demo
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn pid(&self) -> u32 {
        self.process.as_ref().map_or(0, |p| p.pty.pid())
    }

    /// Tasten und Eingefügtes an das Programm. Wartet nie, geschrieben wird im eigenen Thread.
    pub fn write(&self, bytes: &[u8]) {
        self.events.out.send(bytes.to_vec());
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        self.term.lock().resize(Size::new(cols, rows));
        if let Some(p) = &self.process {
            p.pty.resize(cols, rows);
        }
    }

    pub fn state(&self) -> ShellState {
        match &*lock(&self.end) {
            None => ShellState::Running,
            Some(Err(e)) => ShellState::Failed(e.clone()),
            Some(Ok(())) => match self.process.as_ref().and_then(|p| p.pty.exit_code()) {
                Some(code) => ShellState::Ended { code },
                None => ShellState::Running,
            },
        }
    }

    /// Neue Ausgabe seit dem letzten Abruf?
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn changed(&self) -> bool {
        self.changed.swap(false, Ordering::SeqCst)
    }
}

impl Shell {
    /// Beendet das Programm samt allem, was es gestartet hat, und die Antworten auf Fragen von ssh.
    /// Die Ausgabe läuft danach zu Ende (Mitschrift), [`Shell::state`] meldet das Ende.
    pub fn kill(&self) {
        self.quit.store(true, Ordering::SeqCst);
        // Danach schließt der Wächter der Pty die Pseudokonsole, und alle Threads enden
        if let Some(p) = &self.process {
            p.job.kill();
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.kill();
    }
}

fn new_term(size: (u16, u16), events: Events) -> Arc<FairMutex<Term<Events>>> {
    let config = Config { scrolling_history: HISTORY, ..Config::default() };
    Arc::new(FairMutex::new(Term::new(config, &Size::new(size.0, size.1), events)))
}

/// Schreibt die Warteschlange in die Pseudokonsole, bis kein Sender mehr da ist. Nach einem Fehler
/// (Programm zu Ende) wird nur noch geleert.
fn write(pty: &Pty, queue: mpsc::Receiver<Vec<u8>>) {
    let mut broken = false;
    for bytes in queue {
        if !broken {
            broken = pty.write(&bytes).is_err();
        }
    }
}

/// Liest, bis die Pseudokonsole zu ist
fn read(mut from: Box<dyn Read + Send>, to: mpsc::SyncSender<Chunk>) {
    loop {
        let mut buf = vec![0u8; BLOCK];
        let chunk = match from.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => {
                buf.truncate(n);
                Ok(buf)
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => Err(e.to_string()),
        };
        let last = chunk.is_err();
        if to.send(chunk).is_err() || last {
            return;
        }
    }
}

/// Verarbeiter: füttert die Blöcke ins Terminal
struct Pump {
    term: Arc<FairMutex<Term<Events>>>,
    changed: Arc<AtomicBool>,
    end: Arc<Mutex<Option<Result<(), String>>>>,
    /// Beendet die Antworten auf Fragen von ssh, sobald die Ausgabe zu Ende ist: das Kennwort steht
    /// dann nicht mehr im Speicher, auch wenn der Tab mit der Fehlermeldung stehen bleibt
    quit: Arc<AtomicBool>,
    wake: fn(),
    record: Option<Recorder>,
}

/// Ein Block (`bytes`) ins Terminal, ohne `bytes` das Ende einer synchronisierten Ausgabe nach der
/// Frist. Mit Mitschrift geht beides durch deren Vermittler, damit sie jede Zeile sieht, die oben
/// aus dem Bild läuft, auch die gepufferten der synchronisierten Ausgabe.
fn advance(parser: &mut Processor<StdSyncHandler>, term: &mut Term<Events>, record: Option<&mut Recorder>, bytes: Option<&[u8]>) {
    match (record, bytes) {
        (Some(rec), Some(bytes)) => parser.advance(&mut rec.feed(term), bytes),
        (Some(rec), None) => parser.stop_sync(&mut rec.feed(term)),
        (None, Some(bytes)) => parser.advance(term, bytes),
        (None, None) => parser.stop_sync(term),
    }
}

impl Pump {
    fn run(mut self, rx: mpsc::Receiver<Chunk>) {
        let mut parser: Processor<StdSyncHandler> = Processor::new();
        let end = loop {
            let next = match parser.sync_timeout().sync_timeout() {
                Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match next {
                Ok(Ok(bytes)) => {
                    advance(&mut parser, &mut self.term.lock(), self.record.as_mut(), Some(&bytes));
                }
                Ok(Err(e)) => break Err(e),
                // Synchronisierte Ausgabe ohne Ende: nach der Frist zeigen, was da ist
                Err(RecvTimeoutError::Timeout) => advance(&mut parser, &mut self.term.lock(), self.record.as_mut(), None),
                Err(RecvTimeoutError::Disconnected) => break Ok(()),
            }
            // Geschrieben wird außerhalb der Sperre
            if let Some(rec) = &mut self.record {
                rec.flush();
            }
            self.changed.store(true, Ordering::SeqCst);
            (self.wake)();
        };
        let rest = {
            let mut term = self.term.lock();
            if parser.sync_timeout().sync_timeout().is_some() {
                advance(&mut parser, &mut term, self.record.as_mut(), None);
            }
            self.record.as_mut().map(|rec| rec.rest(&term))
        };
        if let (Some(rec), Some(rest)) = (&mut self.record, rest) {
            rec.finish(&rest);
        }
        // ssh ist zu Ende, es fragt nichts mehr
        self.quit.store(true, Ordering::SeqCst);
        *lock(&self.end) = Some(end);
        self.changed.store(true, Ordering::SeqCst);
        (self.wake)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::grid::Dimensions;
    use crate::term::transcript::{Recorder, Transcript};
    use alacritty_terminal::index::{Column, Point};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

    fn system(exe: &str) -> PathBuf {
        PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32").join(exe)
    }

    fn login() -> Askpass {
        Askpass { password: Zeroizing::default(), key_file: String::new(), passphrase: Zeroizing::default(), forget_key: None, desk: Desk::default() }
    }

    fn nothing() {}

    fn run(exe: &str, args: &[&str], size: (u16, u16)) -> Shell {
        Shell::start(&system(exe), args.iter().map(|a| a.to_string()).collect(), login(), size, nothing, None).unwrap()
    }

    fn wait_end(s: &Shell, secs: u64) -> ShellState {
        let until = Instant::now() + Duration::from_secs(secs);
        loop {
            match s.state() {
                ShellState::Running if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                ShellState::Running => panic!("Programm endet nicht"),
                st => return st,
            }
        }
    }

    /// Gitter samt Zurückscrollen als Text
    fn text(term: &Term<Events>) -> String {
        let g = term.grid();
        term.bounds_to_string(Point::new(g.topmost_line(), Column(0)), Point::new(g.bottommost_line(), g.last_column()))
    }

    /// Prozesse mit sichtbaren Fenstern oben auf dem Desktop
    fn visible_window_pids() -> Vec<u32> {
        use windows_sys::Win32::Foundation::{HWND, LPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};
        unsafe extern "system" fn each(w: HWND, out: LPARAM) -> i32 {
            // SAFETY: `out` ist der Vec unten, lebt während EnumWindows
            unsafe {
                if IsWindowVisible(w) != 0 {
                    let mut pid = 0;
                    GetWindowThreadProcessId(w, &mut pid);
                    (*(out as *mut Vec<u32>)).push(pid);
                }
            }
            1
        }
        let mut pids: Vec<u32> = Vec::new();
        // SAFETY: Rückruf und Zeiger passen zueinander
        unsafe { EnumWindows(Some(each), &mut pids as *mut _ as LPARAM) };
        pids
    }

    #[test]
    fn shell_shows_program_output() {
        let s = run("cmd.exe", &["/c", "echo", "hallo-terminal"], (80, 25));
        assert_eq!(wait_end(&s, 20), ShellState::Ended { code: 0 });
        assert!(text(&s.term()).contains("hallo-terminal"), "{}", text(&s.term()));
        assert!(s.changed());
        assert!(!s.changed());
    }

    #[test]
    fn shell_exit_code_kept() {
        let s = run("cmd.exe", &["/c", "exit", "3"], (80, 25));
        assert_eq!(wait_end(&s, 20), ShellState::Ended { code: 3 });
    }

    #[test]
    fn shell_resize_reaches_program() {
        let ps = "WindowsPowerShell\\v1.0\\powershell.exe";
        let s = run(ps, &["-NoProfile", "-Command", "$Host.UI.RawUI.WindowSize.Width"], (100, 30));
        assert_eq!(wait_end(&s, 30), ShellState::Ended { code: 0 });
        assert!(text(&s.term()).lines().any(|l| l.trim() == "100"), "{}", text(&s.term()));
        // Später geändert: das Programm liest die Breite erst nach einer Pause
        let s = run(ps, &["-NoProfile", "-Command", "Start-Sleep -Milliseconds 1500; $Host.UI.RawUI.WindowSize.Width"], (80, 25));
        s.resize(120, 30);
        assert_eq!(wait_end(&s, 30), ShellState::Ended { code: 0 });
        assert!(text(&s.term()).lines().any(|l| l.trim() == "120"), "{}", text(&s.term()));
        assert_eq!(s.term().columns(), 120);
    }

    #[test]
    fn shell_fast_output_does_not_block() {
        let s = run("cmd.exe", &["/c", "for /L %i in (1,1,20000) do @echo Zeile %i"], (80, 25));
        // Nur gegen ein Programm, das hängt: cmd.exe allein brauchte für diese Zeilen auf einem zähen
        // Rechner schon 33 Sekunden
        let (until, mut worst) = (Instant::now() + Duration::from_secs(300), Duration::ZERO);
        while s.state() == ShellState::Running {
            assert!(Instant::now() < until, "Programm endet nicht");
            let at = Instant::now();
            drop(s.term());
            worst = worst.max(at.elapsed());
            std::thread::sleep(Duration::from_millis(5));
        }
        eprintln!("Sperre höchstens {worst:?}");
        // Gemessen wird die Wartezeit samt Thread-Wechsel: im Leerlauf unter 1 ms, in der vollen
        // Suite auf belastetem Rechner schon 78 ms gesehen (Release-Bau 1.6.1). Die Grenze soll nur
        // erkennen, dass die Sperre über die ganze Ausgabe gehalten wird, das wären Sekunden.
        assert!(worst < Duration::from_millis(500), "Sperre {worst:?}");
        assert_eq!(s.state(), ShellState::Ended { code: 0 });
        assert!(text(&s.term()).contains("Zeile 20000"));
    }

    #[test]
    fn closing_kills_process() {
        let s = run("PING.EXE", &["-n", "60", "127.0.0.1"], (80, 25));
        // SAFETY: Handle wird geprüft und gehört danach dem Test
        let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, s.pid()) };
        assert!(!h.is_null());
        let h = unsafe { OwnedHandle::from_raw_handle(h as _) };
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(s.state(), ShellState::Running);
        // Weder das Programm noch die Konsole dazu (conhost, von uns gestartet) zeigt ein Fenster
        let ours: Vec<u32> = crate::vnc::ssh::processes().into_iter().filter(|&(_, parent)| parent == std::process::id()).map(|(pid, _)| pid).collect();
        let shown = visible_window_pids();
        assert!(!shown.contains(&s.pid()) && !ours.iter().any(|p| shown.contains(p)), "sichtbares Fenster");
        drop(s);
        // SAFETY: eigenes Handle
        assert_eq!(unsafe { WaitForSingleObject(h.as_raw_handle() as HANDLE, 5000) }, WAIT_OBJECT_0);
    }

    /// Ist die Ausgabe zu Ende, enden auch die Antworten auf Fragen von ssh (samt Kennwort im
    /// Speicher), auch wenn die Sitzung noch steht (Tab mit Fehlermeldung)
    #[test]
    fn askpass_ends_with_output() {
        let s = run("cmd.exe", &["/c", "exit", "3"], (80, 25));
        assert_eq!(wait_end(&s, 20), ShellState::Ended { code: 3 });
        assert!(s.quit.load(Ordering::SeqCst), "Antworten laufen weiter");
    }

    fn ask(prompt: &str) -> Request {
        Request { prompt: prompt.into(), hint: String::new(), pid: 0 }
    }

    /// Temp-Schlüssel: nach der ersten beantworteten Frage nach seiner Passphrase verschwindet er
    /// nach der Frist, andere Fragen und abgelehnte lassen ihn stehen
    #[test]
    fn temp_key_forgotten_after_passphrase() {
        let dir = std::env::temp_dir().join(format!("rdpm-session-{}-forget", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("rdpm-key-probe");
        std::fs::write(&key, b"x").unwrap();
        let answered = Arc::new(Mutex::new(Vec::new()));
        let inner: Answers = {
            let answered = answered.clone();
            // Die zweite Frage lehnt der Benutzer ab
            Box::new(move |r: Request| {
                let mut seen = answered.lock().unwrap();
                seen.push(r.prompt);
                (seen.len() != 2).then(|| Zeroizing::new("einmal".to_string()))
            })
        };
        let path = key.display().to_string();
        let mut answers = forget_key_after(inner, path.clone(), Duration::from_millis(300));
        assert!(answers(ask("(root@srv1) Password:")).is_some());
        assert!(answers(ask(&format!("Enter passphrase for key '{path}': "))).is_none());
        std::thread::sleep(Duration::from_millis(600));
        assert!(key.exists(), "ohne beantwortete Frage nach der Passphrase bleibt die Datei");
        assert_eq!(answers(ask(&format!("Enter passphrase for key '{path}': "))).map(|a| a.to_string()), Some("einmal".to_string()));
        assert!(key.exists(), "ssh liest die Datei nach der Antwort noch einmal");
        let until = Instant::now() + Duration::from_secs(5);
        while key.exists() {
            assert!(Instant::now() < until, "Temp-Schlüssel bleibt liegen");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(answered.lock().unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn large_write_does_not_block() {
        // ping liest keine Eingabe: die Leitung läuft voll, `write` darf trotzdem nicht warten
        let s = run("PING.EXE", &["-n", "30", "127.0.0.1"], (80, 25));
        let big = vec![b'x'; 8 * 1024 * 1024];
        let at = Instant::now();
        s.write(&big);
        s.write(&big);
        assert!(at.elapsed() < Duration::from_millis(500), "write wartet {:?}", at.elapsed());
        assert_eq!(s.state(), ShellState::Running);
    }

    #[test]
    fn demo_shows_output_and_keeps_input() {
        let s = Shell::demo((40, 5), b"\x1b[31mrot\x1b[0m und normal\r\n");
        assert_eq!(s.state(), ShellState::Running);
        assert!(text(&s.term()).contains("rot und normal"));
        s.feed_demo(b"weiter");
        assert!(text(&s.term()).contains("weiter"));
        assert!(s.changed());
        s.write(b"ls\r");
        s.write(b"x");
        assert_eq!(s.demo_input(), b"ls\rx".to_vec());
        assert!(s.demo_input().is_empty());
        s.resize(60, 10);
        let term = s.term();
        assert_eq!((term.columns(), term.screen_lines()), (60, 10));
    }

    fn transcript(name: &str) -> (Transcript, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rdpm-session-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tr = Transcript::open(&dir, "probe", "root", "srv1", std::time::SystemTime::now()).unwrap();
        let path = tr.path().to_path_buf();
        (tr, path)
    }

    fn logged(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path).unwrap().lines().skip(1).map(str::to_string).collect()
    }

    #[test]
    fn advance_records_synchronized_output() {
        // Synchronisierte Ausgabe ohne Ende: erst nach der Frist (stop_sync) im Terminal, auch dann
        // über die Mitschrift
        let (tr, path) = transcript("sync");
        let mut rec = Recorder::new(tr);
        let mut term = Term::new(Config { scrolling_history: 20, ..Config::default() }, &Size::new(80, 5), Events::default());
        let mut parser: Processor<StdSyncHandler> = Processor::new();
        let lines: String = (1..=50).map(|i| format!("Zeile {i}\r\n")).collect();
        advance(&mut parser, &mut term, Some(&mut rec), Some(format!("\x1b[?2026h{lines}").as_bytes()));
        assert!(parser.sync_timeout().sync_timeout().is_some());
        advance(&mut parser, &mut term, Some(&mut rec), None);
        assert!(parser.sync_timeout().sync_timeout().is_none());
        let rest = rec.rest(&term);
        rec.finish(&rest);
        let want: Vec<String> = (1..=50).map(|i| format!("Zeile {i}")).collect();
        assert_eq!(logged(&path), want);
    }

    #[test]
    fn shell_writes_transcript() {
        let (tr, path) = transcript("shell");
        let args = ["/c", "for /L %i in (1,1,300) do @echo Zeile %i"].iter().map(|a| a.to_string()).collect();
        let s = Shell::start(&system("cmd.exe"), args, login(), (80, 25), nothing, Some(tr)).unwrap();
        assert_eq!(wait_end(&s, 60), ShellState::Ended { code: 0 });
        let got = logged(&path);
        let numbered: Vec<&String> = got.iter().filter(|l| l.starts_with("Zeile ")).collect();
        let want: Vec<String> = (1..=300).map(|i| format!("Zeile {i}")).collect();
        assert_eq!(numbered, want.iter().collect::<Vec<_>>(), "{got:?}");
    }
}
