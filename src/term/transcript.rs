//! Mitschrift des eingebauten Terminals: lesbarer Text dessen, was im Terminal stand, eine Datei je
//! Sitzung unter `<Datenordner>\terminal\<Verbindungsname>\`.
//!
//! Genommen wird nicht der rohe Datenstrom, sondern das Gitter von `Term`: jede Zeile des
//! Hauptbildschirms, sobald sie oben aus dem Bild läuft, und am Ende der Rest. alacritty_terminal
//! meldet das Hinauslaufen weder als Ereignis noch mit einem Zähler, und ein Block von 64 KiB kann
//! mehr Zeilen hinausschieben, als das Zurückscrollen hält. Deshalb steht [`Feed`] zwischen Parser
//! und `Term`: er reicht jeden Aufruf weiter und holt gleich danach die Zeilen ab, die dabei ins
//! Zurückscrollen gewandert sind. Erkannt werden sie an der Zeile, die vorher oben stand: Zeilen
//! wandern im Ringpuffer des Gitters samt ihrem Speicher, die Adresse ihrer ersten Zelle bleibt.
//!
//! Vollbildprogramme (alternativer Bildschirm) kommen nicht hinein, nur ein Vermerk an der Stelle,
//! an der sie liefen.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::cursor_icon::CursorIcon;
use alacritty_terminal::vte::ansi::{
    Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler, Hyperlink, KeyboardModes, KeyboardModesApplyBehavior, LineClearMode, Mode, ModifyOtherKeys,
    NamedPrivateMode, PrivateMode, Rgb, ScpCharPath, ScpUpdateMode, StandardCharset, TabulationClearMode,
};
use alacritty_terminal::Term;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// Vermerk für ein Vollbildprogramm
const FULL_SCREEN: &str = "[Vollbildprogramm]";
/// Höchstlänge des Ordnernamens in Zeichen
const NAME_MAX: usize = 80;

/// Ordnername für eine Verbindung: unerlaubte Zeichen und Steuerzeichen werden `_`, ebenso ein
/// Punkt oder Leerzeichen am Ende; reservierte Gerätenamen (`CON`, `COM1` ...) bekommen `_` davor;
/// höchstens 80 Zeichen; leer wird `_`.
pub fn folder_name(conn_name: &str) -> String {
    let mut name: String = conn_name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    let base = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| base.len() == 4 && base.starts_with(p) && matches!(base.as_bytes()[3], b'1'..=b'9');
    if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT") {
        name.insert(0, '_');
    }
    let mut name: String = name.chars().take(NAME_MAX).collect();
    if name.ends_with(['.', ' ']) {
        name.pop();
        name.push('_');
    }
    if name.is_empty() {
        name.push('_');
    }
    name
}

/// Text ohne Steuerzeichen; Tabs (so legt alacritty sie in Zellen ab) werden Leerzeichen
fn clean(text: &str) -> String {
    text.chars().filter_map(|c| if c == '\t' { Some(' ') } else if c.is_control() { None } else { Some(c) }).collect()
}

/// Die Datei einer Mitschrift. Zeilen sammeln sich im Speicher und gehen mit [`Transcript::flush`]
/// hinaus, damit das Schreiben (auch auf ein Netzlaufwerk) nie unter der Sperre des Terminals läuft.
/// Nach einem Schreibfehler wird nichts mehr geschrieben, sein Grund steht in [`Transcript::failure`].
pub struct Transcript {
    path: PathBuf,
    /// `None` nach einem Schreibfehler und nach dem Abschluss
    file: Option<File>,
    pending: String,
    /// Zuletzt kam der Vermerk für ein Vollbildprogramm
    marked: bool,
    failure: Failure,
}

/// Grund des ersten Schreibfehlers einer Mitschrift (Text des Betriebssystems, nie Inhalt der
/// Sitzung). Geteilt, weil die Mitschrift im Verarbeiter der Sitzung lebt.
pub type Failure = Arc<Mutex<Option<String>>>;

impl Transcript {
    /// Legt die Datei `<data_dir>\terminal\<Ordnername>\JJJJ-MM-TT_HH-MM-SS.log` an (Ortszeit von
    /// `now`, gibt es sie schon: `...-2.log` usw.) und schreibt die Kopfzeile
    /// `# <Datum> <Uhrzeit> <user>@<host>`.
    pub fn open(data_dir: &Path, conn_name: &str, user: &str, host: &str, now: SystemTime) -> std::io::Result<Transcript> {
        let dir = data_dir.join("terminal").join(folder_name(conn_name));
        std::fs::create_dir_all(&dir)?;
        let local = chrono::DateTime::<chrono::Local>::from(now);
        let stem = local.format("%Y-%m-%d_%H-%M-%S").to_string();
        let mut n = 1;
        let (file, path) = loop {
            let path = dir.join(if n == 1 { format!("{stem}.log") } else { format!("{stem}-{n}.log") });
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => break (file, path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
                Err(e) => return Err(e),
            }
        };
        let who = if user.is_empty() { host.to_string() } else { format!("{user}@{host}") };
        let mut file = file;
        file.write_all(format!("# {} {}\r\n", local.format("%Y-%m-%d %H:%M:%S"), clean(&who)).as_bytes())?;
        Ok(Transcript { path, file: Some(file), pending: String::new(), marked: false, failure: Failure::default() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Wohin ein Schreibfehler gemeldet wird
    pub fn failure(&self) -> Failure {
        self.failure.clone()
    }

    fn failed(&mut self, e: std::io::Error) {
        self.file = None;
        let mut f = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        if f.is_none() {
            *f = Some(e.to_string());
        }
    }

    /// Eine Zeile, Steuerzeichen fallen weg
    pub fn line(&mut self, text: &str) {
        if self.file.is_some() {
            self.pending.push_str(&clean(text));
            self.pending.push_str("\r\n");
            self.marked = false;
        }
    }

    /// Vermerk, dass ein Vollbildprogramm lief: einmal je Wechsel, ein zweiter Aufruf ohne Zeile
    /// dazwischen schreibt nichts
    pub fn full_screen(&mut self) {
        if !self.marked {
            self.line(FULL_SCREEN);
            self.marked = true;
        }
    }

    /// Schreibt, was sich gesammelt hat
    pub fn flush(&mut self) {
        if let Some(file) = &mut self.file {
            if !self.pending.is_empty() {
                if let Err(e) = file.write_all(self.pending.as_bytes()) {
                    self.failed(e);
                }
            }
        }
        self.pending.clear();
    }

    /// Schreibt `rest` (was zum Schluss noch im Bild steht) und schließt die Datei. Danach kommt
    /// nichts mehr hinzu.
    pub fn finish(&mut self, rest: &[String]) {
        for line in rest {
            self.line(line);
        }
        self.flush();
        if let Some(file) = self.file.take() {
            if let Err(e) = file.sync_all() {
                self.failed(e);
            }
        }
    }
}

/// Zeile des Gitters als Text, dazu ob sie in der nächsten weitergeht (umgebrochen)
type Row = (String, bool);

fn row_at<T>(term: &Term<T>, line: Line) -> Row {
    let row = &term.grid()[line];
    let cols = term.columns();
    let mut text = String::with_capacity(cols);
    for col in 0..cols {
        let cell = &row[Column(col)];
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        text.push(cell.c);
        text.extend(cell.zerowidth().unwrap_or_default());
    }
    let mut text = clean(&text);
    let wraps = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
    if !wraps {
        text.truncate(text.trim_end_matches(' ').len());
    }
    (text, wraps)
}

/// Sichtbare Zeilen von oben, ohne leere am Ende
fn screen_rows<T>(term: &Term<T>) -> Vec<Row> {
    let mut rows: Vec<Row> = (0..term.screen_lines() as i32).map(|l| row_at(term, Line(l))).collect();
    while rows.last().is_some_and(|(text, wraps)| text.is_empty() && !wraps) {
        rows.pop();
    }
    rows
}

fn alt<T>(term: &Term<T>) -> bool {
    term.mode().contains(TermMode::ALT_SCREEN)
}

/// Kennung der Zeile `line`: Adresse ihrer ersten Zelle, die wandert mit der Zeile durch den Ringpuffer
fn row_id<T>(term: &Term<T>, line: Line) -> usize {
    &term.grid()[line][Column(0)] as *const Cell as usize
}

/// Steht die Zeile `id` jetzt im Zurückscrollen? Dann so viele Zeilen sind seither hinausgelaufen.
/// Mehr als ein Bild auf einmal geht nicht (Löschen des Bildes, Größenänderung).
fn scrolled_by<T>(term: &Term<T>, id: usize) -> Option<usize> {
    let history = term.grid().history_size();
    (1..=history.min(term.screen_lines())).find(|&k| row_id(term, Line(-(k as i32))) == id)
}

/// Mitschrift samt dem, was sie über das Gitter wissen muss. Lebt im Verarbeiter der Sitzung.
pub struct Recorder {
    transcript: Transcript,
    /// So viele Zeilen oben im Bild stehen schon in der Mitschrift: das Fenster wurde höher, und
    /// alacritty hat sie aus dem Zurückscrollen zurückgeholt
    done: usize,
    /// Umgebrochene Zeile, deren Rest noch im Bild steht
    partial: String,
    /// Vermerke für Vollbildprogramme: vor dieser Zeile des Bildes (von oben, aufsteigend)
    marks: Vec<usize>,
    /// Hauptbildschirm beim Wechsel ins Vollbild: endet die Sitzung darin, ist das der Rest
    saved: Option<Vec<Row>>,
    /// Oberste Zeile und Spaltenzahl nach dem letzten Block, um eine Größenänderung dazwischen zu sehen
    last: Option<(usize, usize)>,
}

impl Recorder {
    pub fn new(transcript: Transcript) -> Recorder {
        Recorder { transcript, done: 0, partial: String::new(), marks: Vec::new(), saved: None, last: None }
    }

    /// Vermittler für einen Block: an ihn statt an `term` füttert der Parser
    pub fn feed<'a, T: EventListener>(&'a mut self, term: &'a mut Term<T>) -> Feed<'a, T> {
        self.between_blocks(term);
        Feed { term, rec: self }
    }

    /// Schreibt die gesammelten Zeilen. Außerhalb der Sperre des Terminals aufrufen.
    pub fn flush(&mut self) {
        self.transcript.flush()
    }

    /// Am Ende der Sitzung, unter der Sperre: sammelt alles bis auf den Rest im Bild und gibt den
    /// zurück, für [`Recorder::finish`]
    pub fn rest<T: EventListener>(&mut self, term: &Term<T>) -> Vec<String> {
        self.between_blocks(term);
        let rows = if alt(term) { self.saved.take().unwrap_or_default() } else { screen_rows(term) };
        self.rows(rows)
    }

    /// Schreibt den Rest und schließt die Datei
    pub fn finish(&mut self, rest: &[String]) {
        self.transcript.finish(rest)
    }

    /// Zwischen zwei Blöcken kann sich nur die Größe geändert haben. Niedriger schiebt oben Zeilen
    /// ins Zurückscrollen, höher holt sie wieder ins Bild. Bei anderer Breite bricht alacritty alles
    /// neu um, dann lassen sich die Zeilen nicht zuordnen: dort können ein paar fehlen oder doppelt
    /// kommen.
    fn between_blocks<T>(&mut self, term: &Term<T>) {
        let Some((top, cols)) = self.last.take() else { return };
        if alt(term) || cols != term.columns() || row_id(term, Line(0)) == top {
            return;
        }
        if let Some(k) = scrolled_by(term, top) {
            self.scrolled(term, k);
        } else if let Some(j) = (1..term.screen_lines() as i32).find(|&j| row_id(term, Line(j)) == top) {
            let j = j as usize;
            self.done += j;
            self.marks.iter_mut().for_each(|m| *m += j);
        }
    }

    /// Die obersten `k` Zeilen sind eben ins Zurückscrollen gewandert
    fn scrolled<T>(&mut self, term: &Term<T>, k: usize) {
        for i in 0..k {
            self.mark_before(i);
            if i >= self.done {
                let row = row_at(term, Line(i as i32 - k as i32));
                self.row(row);
            }
        }
        self.done = self.done.saturating_sub(k);
        self.marks.retain(|&m| m >= k);
        self.marks.iter_mut().for_each(|m| *m -= k);
    }

    /// Schreibt die Vermerke, die vor Zeile `i` gehören
    fn mark_before(&mut self, i: usize) {
        while self.marks.first() == Some(&i) {
            self.marks.remove(0);
            if !self.partial.is_empty() {
                self.transcript.line(&std::mem::take(&mut self.partial));
            }
            self.transcript.full_screen();
        }
    }

    fn row(&mut self, (text, wraps): Row) {
        self.partial.push_str(&text);
        if !wraps {
            self.transcript.line(&std::mem::take(&mut self.partial));
        }
    }

    /// Zeilen des Bildes von oben, die jetzt verschwinden (Ende, Zurücksetzen). Gibt die Zeilen nach
    /// dem letzten Vermerk zurück, die davor gehen gleich in die Mitschrift.
    fn rows(&mut self, rows: Vec<Row>) -> Vec<String> {
        let mut rest: Vec<String> = Vec::new();
        let n = rows.len();
        for (i, (text, wraps)) in rows.into_iter().enumerate() {
            if self.marks.first() == Some(&i) {
                for line in rest.drain(..) {
                    self.transcript.line(&line);
                }
                self.mark_before(i);
            }
            if i >= self.done {
                self.partial.push_str(&text);
                if !wraps {
                    rest.push(std::mem::take(&mut self.partial));
                }
            }
        }
        if !self.partial.is_empty() {
            rest.push(std::mem::take(&mut self.partial));
        }
        if self.marks.iter().any(|&m| m >= n) {
            for line in rest.drain(..) {
                self.transcript.line(&line);
            }
            self.transcript.full_screen();
        }
        self.marks.clear();
        self.done = 0;
        rest
    }

    /// Wechsel ins Vollbild: Vermerk an der Stelle des Cursors, Hauptbildschirm merken
    fn enter_full_screen<T>(&mut self, term: &Term<T>) {
        let cursor = &term.grid().cursor;
        let at = cursor.point.line.0.max(0) as usize + usize::from(cursor.point.column.0 > 0 || cursor.input_needs_wrap);
        if self.marks.last() != Some(&at) {
            self.marks.push(at);
            self.marks.sort_unstable();
        }
        self.saved = Some(screen_rows(term));
    }
}

/// Reicht jeden Aufruf des Parsers an `Term` weiter und führt dabei die Mitschrift. Lebt für einen
/// Block, danach merkt er sich die oberste Zeile.
pub struct Feed<'a, T: EventListener> {
    term: &'a mut Term<T>,
    rec: &'a mut Recorder,
}

impl<T: EventListener> Feed<'_, T> {
    /// Führt `f` aus und holt danach ab, was oben aus dem Hauptbildschirm gelaufen ist
    #[inline]
    fn watch<R>(&mut self, f: impl FnOnce(&mut Term<T>) -> R) -> R {
        if alt(self.term) {
            let r = f(self.term);
            if !alt(self.term) {
                self.rec.saved = None;
            }
            return r;
        }
        let top = row_id(self.term, Line(0));
        let r = f(self.term);
        if !alt(self.term) && row_id(self.term, Line(0)) != top {
            if let Some(k) = scrolled_by(self.term, top) {
                self.rec.scrolled(self.term, k);
            }
        }
        r
    }
}

impl<T: EventListener> Drop for Feed<'_, T> {
    fn drop(&mut self) {
        self.rec.last = (!alt(self.term)).then(|| (row_id(self.term, Line(0)), self.term.columns()));
    }
}

/// Jede Methode von `Handler` ausdrücklich, damit keine still auf die leere Standardumsetzung des
/// Traits fällt. Fehlt hier eine, prüft das `feed_forwards_every_call`.
macro_rules! forward {
    ($($name:ident($($arg:ident: $ty:ty),*);)*) => {
        $(
            #[inline]
            fn $name(&mut self, $($arg: $ty),*) {
                self.watch(|t| <Term<T> as Handler>::$name(t, $($arg),*))
            }
        )*
    };
}

impl<T: EventListener> Handler for Feed<'_, T> {
    forward! {
        set_title(a0: Option<String>);
        set_cursor_style(a0: Option<CursorStyle>);
        set_cursor_shape(a0: CursorShape);
        input(a0: char);
        goto(a0: i32, a1: usize);
        goto_line(a0: i32);
        goto_col(a0: usize);
        insert_blank(a0: usize);
        move_up(a0: usize);
        move_down(a0: usize);
        identify_terminal(a0: Option<char>);
        device_status(a0: usize);
        move_forward(a0: usize);
        move_backward(a0: usize);
        move_down_and_cr(a0: usize);
        move_up_and_cr(a0: usize);
        put_tab(a0: u16);
        backspace();
        carriage_return();
        linefeed();
        bell();
        substitute();
        newline();
        set_horizontal_tabstop();
        scroll_up(a0: usize);
        scroll_down(a0: usize);
        insert_blank_lines(a0: usize);
        delete_lines(a0: usize);
        erase_chars(a0: usize);
        delete_chars(a0: usize);
        move_backward_tabs(a0: u16);
        move_forward_tabs(a0: u16);
        save_cursor_position();
        restore_cursor_position();
        clear_line(a0: LineClearMode);
        clear_screen(a0: ClearMode);
        clear_tabs(a0: TabulationClearMode);
        set_tabs(a0: u16);
        reverse_index();
        terminal_attribute(a0: Attr);
        set_mode(a0: Mode);
        unset_mode(a0: Mode);
        report_mode(a0: Mode);
        unset_private_mode(a0: PrivateMode);
        report_private_mode(a0: PrivateMode);
        set_scrolling_region(a0: usize, a1: Option<usize>);
        set_keypad_application_mode();
        unset_keypad_application_mode();
        set_active_charset(a0: CharsetIndex);
        configure_charset(a0: CharsetIndex, a1: StandardCharset);
        set_color(a0: usize, a1: Rgb);
        dynamic_color_sequence(a0: String, a1: usize, a2: &str);
        reset_color(a0: usize);
        clipboard_store(a0: u8, a1: &[u8]);
        clipboard_load(a0: u8, a1: &str);
        decaln();
        push_title();
        pop_title();
        text_area_size_pixels();
        text_area_size_chars();
        set_hyperlink(a0: Option<Hyperlink>);
        set_mouse_cursor_icon(a0: CursorIcon);
        report_keyboard_mode();
        push_keyboard_mode(a0: KeyboardModes);
        pop_keyboard_modes(a0: u16);
        set_keyboard_mode(a0: KeyboardModes, a1: KeyboardModesApplyBehavior);
        set_modify_other_keys(a0: ModifyOtherKeys);
        report_modify_other_keys();
        set_scp(a0: ScpCharPath, a1: ScpUpdateMode);
    }

    /// Der einzige Weg ins Vollbild (1049): vorher Vermerk und Hauptbildschirm merken
    fn set_private_mode(&mut self, mode: PrivateMode) {
        if !alt(self.term) && mode == PrivateMode::Named(NamedPrivateMode::SwapScreenAndSetRestoreCursor) {
            self.rec.enter_full_screen(self.term);
        }
        self.watch(|t| <Term<T> as Handler>::set_private_mode(t, mode))
    }

    /// Löscht Bild und Zurückscrollen: was noch im Bild steht, vorher in die Mitschrift
    fn reset_state(&mut self) {
        let rows = if alt(self.term) { self.rec.saved.take().unwrap_or_default() } else { screen_rows(self.term) };
        for line in self.rec.rows(rows) {
            self.rec.transcript.line(&line);
        }
        self.watch(|t| <Term<T> as Handler>::reset_state(t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::Event;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::term::color::COUNT;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
    use chrono::TimeZone;
    use std::sync::{Arc, Mutex};

    /// Hält fest, was das Terminal meldet (Antworten, Titel, Glocke)
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<String>>>);

    impl EventListener for Log {
        fn send_event(&self, event: Event) {
            self.0.lock().unwrap().push(format!("{event:?}"));
        }
    }

    /// Spalten, Zeilen
    struct Size(usize, usize);

    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            self.1
        }

        fn screen_lines(&self) -> usize {
            self.1
        }

        fn columns(&self) -> usize {
            self.0
        }
    }

    fn term(cols: usize, rows: usize, history: usize, log: &Log) -> Term<Log> {
        Term::new(Config { scrolling_history: history, ..Config::default() }, &Size(cols, rows), log.clone())
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rdpm-transcript-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn at(h: u32, m: u32, s: u32) -> SystemTime {
        chrono::Local.with_ymd_and_hms(2026, 12, 21, h, m, s).unwrap().into()
    }

    /// `Zeile a` bis `Zeile b`, bunt, je mit Zeilenende
    fn numbered(a: usize, b: usize) -> String {
        (a..=b).map(|i| format!("\x1b[1;3{}mZeile {i}\x1b[0m\r\n", i % 8)).collect()
    }

    fn plain(a: usize, b: usize) -> Vec<String> {
        (a..=b).map(|i| format!("Zeile {i}")).collect()
    }

    /// Terminal mit Mitschrift, gefüttert wie im Verarbeiter der Sitzung: je Block über den Vermittler
    struct Run {
        term: Term<Log>,
        rec: Recorder,
        parser: Processor<StdSyncHandler>,
        path: PathBuf,
        log: Log,
    }

    impl Run {
        fn new(name: &str, cols: usize, rows: usize, history: usize) -> Run {
            let tr = Transcript::open(&test_dir(name), "srv", "root", "srv1", SystemTime::now()).unwrap();
            let path = tr.path().to_path_buf();
            let log = Log::default();
            Run { term: term(cols, rows, history, &log), rec: Recorder::new(tr), parser: Processor::new(), path, log }
        }

        fn feed(&mut self, bytes: &[u8]) {
            self.parser.advance(&mut self.rec.feed(&mut self.term), bytes);
            self.rec.flush();
        }

        /// Schließt ab: ganze Datei
        fn finish_raw(mut self) -> String {
            let rest = self.rec.rest(&self.term);
            self.rec.finish(&rest);
            std::fs::read_to_string(&self.path).unwrap()
        }

        /// Schließt ab: Zeilen ohne Kopfzeile
        fn finish(self) -> Vec<String> {
            self.finish_raw().lines().skip(1).map(str::to_string).collect()
        }
    }

    #[test]
    fn folder_name_is_safe() {
        assert_eq!(folder_name("srv/01:test?"), "srv_01_test_");
        assert_eq!(folder_name("CON"), "_CON");
        assert_eq!(folder_name("a. "), "a._");
        assert_eq!(folder_name(&"x".repeat(200)).chars().count(), 80);
        assert_eq!(folder_name(""), "_");
        assert_eq!(folder_name("com1.txt"), "_com1.txt");
        assert_eq!(folder_name("lpt9"), "_lpt9");
        assert_eq!(folder_name("Console"), "Console");
        assert_eq!(folder_name("a<b>c\"d|e*f\\g\u{7}h"), "a_b_c_d_e_f_g_h");
        // nach dem Kürzen endet es auf Punkt: der wird ersetzt
        assert_eq!(folder_name(&format!("{}. x", "ä".repeat(79))), format!("{}_", "ä".repeat(79)));
    }

    #[test]
    fn transcript_file_and_header() {
        let dir = test_dir("header");
        let now = at(14, 5, 12);
        let mut a = Transcript::open(&dir, "srv/01", "root", "srv1", now).unwrap();
        let first = dir.join("terminal").join("srv_01").join("2026-12-21_14-05-12.log");
        assert_eq!(a.path(), first);
        let b = Transcript::open(&dir, "srv/01", "root", "srv1", now).unwrap();
        assert_eq!(b.path(), dir.join("terminal").join("srv_01").join("2026-12-21_14-05-12-2.log"));
        a.line("x\u{1b}[31my\tz");
        a.finish(&["ende".to_string()]);
        let text = std::fs::read_to_string(&first).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines, ["# 2026-12-21 14:05:12 root@srv1", "x[31my z", "ende"]);
        // nach dem Abschluss kommt nichts mehr hinzu
        a.line("spaet");
        a.finish(&[]);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), text);
        drop(b);
    }

    /// Ein Schreibfehler bleibt nicht still: sein Grund steht in `failure`, ohne Inhalt
    #[test]
    fn transcript_write_error_is_reported() {
        let dir = test_dir("failure");
        let mut a = Transcript::open(&dir, "srv", "root", "srv1", at(9, 0, 0)).unwrap();
        let failure = a.failure();
        assert!(failure.lock().unwrap().is_none());
        // Nur zum Lesen geöffnet: Schreiben scheitert
        a.file = Some(File::open(a.path()).unwrap());
        a.line("geheimer Inhalt");
        a.flush();
        let why = failure.lock().unwrap().clone().expect("Grund gemeldet");
        assert!(!why.is_empty() && !why.contains("geheimer"), "{why}");
        a.line("danach");
        a.finish(&[]);
        assert_eq!(failure.lock().unwrap().as_deref(), Some(why.as_str()), "nur der erste Fehler");
    }

    #[test]
    fn transcript_lines_from_term() {
        let mut r = Run::new("lines", 80, 5, 10_000);
        r.feed(numbered(1, 12).as_bytes());
        r.feed(b"\x1b[?1049hVollbild-Inhalt\r\nnoch mehr\r\n\x1b[?1049l");
        r.feed(b"danach\r\n");
        let raw = r.finish_raw();
        assert!(!raw.chars().any(|c| c.is_control() && c != '\r' && c != '\n'), "{raw:?}");
        assert!(!raw.contains("Vollbild-Inhalt") && !raw.contains("noch mehr"), "{raw}");
        let got: Vec<String> = raw.lines().skip(1).map(str::to_string).collect();
        let mut want = plain(1, 12);
        want.push("[Vollbildprogramm]".into());
        want.push("danach".into());
        assert_eq!(got, want);
    }

    #[test]
    fn transcript_block_larger_than_history() {
        // Ein Block schiebt viel mehr Zeilen hinaus, als das Zurückscrollen hält
        let mut r = Run::new("history", 80, 5, 20);
        r.feed(numbered(1, 500).as_bytes());
        assert_eq!(r.finish(), plain(1, 500));
    }

    #[test]
    fn transcript_joins_wrapped_lines() {
        let mut r = Run::new("wrap", 80, 5, 10_000);
        r.feed(format!("{}\r\n{}", "A".repeat(200), numbered(1, 10)).as_bytes());
        r.feed("B".repeat(100).as_bytes());
        let mut want = vec!["A".repeat(200)];
        want.extend(plain(1, 10));
        want.push("B".repeat(100));
        assert_eq!(r.finish(), want);
    }

    #[test]
    fn transcript_wide_chars_and_tabs() {
        let mut r = Run::new("wide", 20, 5, 10_000);
        r.feed("a\tb 日本 e\u{301}\r\n".as_bytes());
        assert_eq!(r.finish(), ["a       b 日本 e\u{301}"]);
    }

    #[test]
    fn transcript_keeps_cleared_screen() {
        let mut r = Run::new("clear", 80, 5, 10_000);
        r.feed(b"eins\r\nzwei\r\n\x1b[H\x1b[2Jdrei\r\n");
        assert_eq!(r.finish(), ["eins", "zwei", "drei"]);
    }

    #[test]
    fn transcript_keeps_screen_on_reset() {
        let mut r = Run::new("reset", 80, 5, 10_000);
        r.feed(numbered(1, 3).as_bytes());
        r.feed(b"\x1bcnach\r\n");
        let mut want = plain(1, 3);
        want.push("nach".into());
        assert_eq!(r.finish(), want);
    }

    #[test]
    fn transcript_survives_resize() {
        let mut r = Run::new("resize", 80, 10, 10_000);
        r.feed(numbered(1, 8).as_bytes());
        // niedriger: Zeilen wandern zwischen zwei Blöcken ins Zurückscrollen
        r.term.resize(Size(80, 5));
        r.feed(numbered(9, 11).as_bytes());
        // höher: Zeilen kommen aus dem Zurückscrollen wieder ins Bild
        r.term.resize(Size(80, 12));
        r.feed(numbered(12, 13).as_bytes());
        r.feed(numbered(14, 30).as_bytes());
        assert_eq!(r.finish(), plain(1, 30));
    }

    #[test]
    fn transcript_end_in_full_screen() {
        let mut r = Run::new("endalt", 80, 5, 10_000);
        r.feed(numbered(1, 3).as_bytes());
        r.feed(b"\x1b[?1049hgeheim\r\n");
        let mut want = plain(1, 3);
        want.push("[Vollbildprogramm]".into());
        assert_eq!(r.finish(), want);
    }

    #[test]
    fn transcript_marks_each_full_screen_once() {
        let mut r = Run::new("marks", 80, 5, 10_000);
        r.feed(b"$ vim a\r\n\x1b[?1049hx\x1b[?1049l$ vim b\r\n\x1b[?1049hy\x1b[?1049h\x1b[?1049lfertig\r\n");
        r.feed(numbered(1, 6).as_bytes());
        let mut want: Vec<String> = ["$ vim a", "[Vollbildprogramm]", "$ vim b", "[Vollbildprogramm]", "fertig"].map(String::from).to_vec();
        want.extend(plain(1, 6));
        assert_eq!(r.finish(), want);
    }

    /// Alles, was am Zustand des Terminals sichtbar ist
    fn state(t: &Term<Log>) -> String {
        let colors: Vec<_> = (0..COUNT).map(|i| t.colors()[i]).collect();
        format!("{:?}\n{:?}\n{:?}\n{colors:?}\n{:?}", t.grid(), t.mode(), t.cursor_style(), t.grid().cursor.point)
    }

    #[test]
    fn feed_forwards_every_call() {
        // Möglichst jede Methode von `Handler`: Text, Cursor, Löschen, Bereiche, Tabs, Modi,
        // Zeichensätze, Farben, Antworten, Titel, Tastaturmodi, Vollbild, Zurücksetzen
        let chunks: Vec<String> = vec![
            "Hallo \x1b[1;31mrot\x1b[0m\tTab\x08\x08X\r\n".into(),
            "\x1b]0;Titel\x07\x1b]2;Fenster\x1b\\\x1b[22t\x1b[23t".into(),
            "\x1b[5;10H*\x1b[2A+\x1b[3B-\x1b[4C/\x1b[2D|\x1b[E\x1b[F\x1b[7G\x1b[3d#".into(),
            "\x1b[2@\x1b[3P\x1b[2X\x1b[2L\x1b[1M".into(),
            "\x1b[2;4r\x1b[3S\x1b[2T\x1b[r".into(),
            "\x1b[1;5H\x1bH\x1b[3g\x1b[0g\x1b[2I\x1b[1Z_".into(),
            "\x1b7\x1b[10;10H\x1b8\x1b[s\x1b[3;3H\x1b[u".into(),
            "\x1b[K\x1b[1K\x1b[2K\x1b[J\x1b[1J".into(),
            "\x1b[10;1H\x1bM\x1bD\x1bE".into(),
            format!("\x1b[4hins\x1b[4l\x1b[?7l{}\x1b[?7h\x1b[20h\x1b[20l\x1b[?6h\x1b[?6l", "x".repeat(100)),
            "\x1b(0lqk\x1b(B\x1b)0\x0eq\x0f".into(),
            "\x1b]4;1;rgb:12/34/56\x07\x1b]104;1\x07\x1b]10;?\x07\x1b]11;#102030\x07\x1b]4;2;?\x07".into(),
            "\x1b[6n\x1b[5n\x1b[c\x1b[>c\x1b[14t\x1b[18t".into(),
            // mit id: ohne zählt alacritty eine Kennung über alle Terminals hoch
            "\x1b]8;id=a;https://example.org\x1b\\Link\x1b]8;;\x1b\\".into(),
            "\x1b[2 q\x1b[?12h\x1b[?25l\x1b[?25h".into(),
            "\x1b[>1u\x1b[?u\x1b[=3;1u\x1b[<1u\x1b[>4;2m\x1b[?4m".into(),
            "\x1b[4$p\x1b[?25$p\x1b=\x1b>".into(),
            "\x1b#8\x1b[2J\x1b[H".into(),
            "\x1b]52;c;aGFsbG8=\x07\x1b]52;c;?\x07\x1b]22;pointer\x07".into(),
            "e\u{301} 日本 \x1a\x07a\x1b[3b\x1b[1;1 k".into(),
            "\x1b[?2004h\x1b[?1000h\x1b[?1006h\x1b[?1049hAlt\x1b[2J\x1b[?1049l".into(),
            numbered(1, 30),
            "\x1bcneu\r\n\x1b[?1049hzwei\x1bc".into(),
            numbered(31, 40),
        ];
        let log = Log::default();
        let mut direct = term(40, 10, 100, &log);
        let mut parser: Processor<StdSyncHandler> = Processor::new();
        let mut r = Run::new("forward", 40, 10, 100);
        for (i, c) in chunks.iter().enumerate() {
            parser.advance(&mut direct, c.as_bytes());
            r.feed(c.as_bytes());
            let (a, b) = (state(&direct), state(&r.term));
            if let Some(at) = a.chars().zip(b.chars()).position(|(x, y)| x != y).or((a.len() != b.len()).then_some(a.len().min(b.len()))) {
                let around = |s: &str| s.chars().skip(at.saturating_sub(150)).take(300).collect::<String>();
                panic!("nach Block {i} {c:?} verschieden ab {at}:\n{}\n{}", around(&a), around(&b));
            }
        }
        let sent = log.0.lock().unwrap().clone();
        assert_eq!(sent, *r.log.0.lock().unwrap());
        assert!(sent.iter().any(|e| e.starts_with("PtyWrite")), "{sent:?}");
    }

    #[test]
    fn feed_is_fast() {
        // Ein voller Block wie im Verarbeiter, großes Gitter
        let block: String = numbered(1, 4000).chars().take(64 * 1024).collect();
        // Je das Beste aus mehreren Läufen: auf einem ausgelasteten Rechner trifft eine Unterbrechung
        // sonst nur eine der beiden Messungen
        let measure = |f: &mut dyn FnMut()| {
            let at = std::time::Instant::now();
            f();
            at.elapsed()
        };
        let mut best = [std::time::Duration::MAX; 2];
        for _ in 0..8 {
            let mut direct = term(200, 60, 10_000, &Log::default());
            let mut parser: Processor<StdSyncHandler> = Processor::new();
            best[0] = best[0].min(measure(&mut || parser.advance(&mut direct, block.as_bytes())));
            let mut r = Run::new("fast", 200, 60, 10_000);
            best[1] = best[1].min(measure(&mut || r.parser.advance(&mut r.rec.feed(&mut r.term), block.as_bytes())));
        }
        let [plain, fed] = best;
        eprintln!("direkt {plain:?}, mit Mitschrift {fed:?}");
        // grob: fängt nur Ausreißer wie ein Kopieren des Bildes je Zeichen
        assert!(fed < plain * 4 + std::time::Duration::from_millis(20), "direkt {plain:?}, mit Mitschrift {fed:?}");
    }
}
