//! Das Terminal im Tab: zeichnet das Gitter einer [`Shell`] und gibt Tasten, Maus, Kopieren und
//! Einfügen weiter, wie im Windows-Terminal (Entwurf, Abschnitt Ziele).
//!
//! Gezeichnet wird je Zeile ein Text mit Abschnitten je Farbe und Art (egui merkt sich unveränderte
//! Zeilen), Hintergründe als Rechtecke über Läufe gleicher Farbe. Zeichen, die nicht ins Raster
//! passen (breite, aus einer Ersatzschrift), stehen einzeln an ihrer Spalte.
//!
//! Die Markierung steht im Terminal selbst (`Term::selection`), so wandert sie beim Scrollen und bei
//! neuer Ausgabe mit.
//!
//! Tasten kommen auf drei Wegen: als `Event::Key`, als `Event::Text` und, weil egui-winit
//! Strg+C/X/V (und Strg/Umschalt+Einfg, Umschalt+Entf) übersetzt, als `Event::Copy`, `Event::Cut`
//! und `Event::Paste`; zu Strg+Einfg legt `window.rs` die Taste dazu, damit es nie ^C schickt.
//! Unter Windows kommt zu Alt+Buchstabe außerdem der Buchstabe als Text (WM_SYSCHAR), der wird
//! nicht noch einmal geschickt.

use super::keys::{key_action, mouse_bytes, paste_bytes, text_bytes, KeyAction};
use super::session::{Events, Shell};
use crate::model::{PuttySettings, PUTTY_DEFAULT_COLOURS};
use crate::theme::TERMINAL;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{RenderableCursor, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use alacritty_terminal::Term;
use egui::text::{ByteIndex, LayoutJob, LayoutSection, TextFormat};
use egui::{pos2, vec2, Color32, CursorIcon, Event, EventFilter, FontFamily, FontId, Galley, Key, Modifiers, PointerButton, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2, ViewportCommand};
use std::collections::HashMap;
use std::sync::Arc;

/// Plätze in [`Look::colours`] (Reihenfolge von PuTTY)
const FG: usize = 0;
const FG_BOLD: usize = 1;
const BG: usize = 2;
const CURSOR_TEXT: usize = 4;
const CURSOR: usize = 5;
/// Ab hier je ANSI-Farbe normal und hell
const ANSI: usize = 6;

/// Halbe Blinkperiode des Cursors in Sekunden (Windows-Standard)
const BLINK: f64 = 0.53;
/// Zeilen je Raste des Mausrads
const WHEEL_LINES: f32 = 3.0;
/// Kleinste Größe (Spalten, Zeilen), die an die Sitzung geht. Darunter ist ein Terminal nicht zu
/// benutzen, so klein wird es nur nebenbei (minimiertes Fenster, eingeklappter oder verdeckter Tab,
/// Ziehen am Rand). Jede Größe geht an den Server, das Programm zeichnet neu, und alacritty bricht
/// die 10.000 Zeilen Rückschau neu um: nach einem Abstecher auf 2 Spalten wäre sie zerhackt.
const MIN_SIZE: (u16, u16) = (10, 2);

/// Aussehen aus den PuTTY-Einstellungen der Verbindung
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub font: FontId,
    /// Die 22 Farben von PuTTY in dessen Reihenfolge ([`crate::model::PUTTY_COLOUR_NAMES`])
    pub colours: [Color32; 22],
    /// 0 Block, 1 Unterstrich, 2 senkrechte Linie
    pub cursor: u8,
    pub blink: bool,
}

impl Look {
    /// Die PuTTY-Vorgabe "Courier New" (oder nichts) wird zur Schrift des Terminals (Cascadia Mono
    /// oder Consolas). Eine andere Schrift steht unter ihrem Namen; [`show`] lädt sie beim ersten
    /// Bild (`load_font`) und zeichnet bis dahin, oder wenn es sie nicht gibt, mit der des Terminals.
    pub fn from_settings(s: &PuttySettings) -> Look {
        let name = s.font.trim();
        let family = if name.is_empty() || name.eq_ignore_ascii_case("Courier New") { FontFamily::Name(TERMINAL.into()) } else { FontFamily::Name(name.into()) };
        // Punkt wie bei PuTTY bei 96 dpi; ein egui-Punkt ist dort ein Pixel
        let size = f32::from(s.font_size.max(4)) * 96.0 / 72.0;
        let colours = std::array::from_fn(|i| {
            let [r, g, b] = s.colours.get(i).copied().unwrap_or(PUTTY_DEFAULT_COLOURS[i]);
            Color32::from_rgb(r, g, b)
        });
        Look { font: FontId::new(size, family), colours, cursor: s.cursor_type.min(2), blink: s.cursor_blink }
    }
}

/// Was die Ansicht zwischen zwei Bildern behält
#[derive(Default)]
pub struct ViewState {
    /// Im nächsten Bild den Tastaturfokus holen (etwa beim Aktivieren des Tabs)
    pub request_focus: bool,
    /// Hatte im letzten Bild den Tastaturfokus
    pub focused: bool,
    /// Ganz unten, nicht zurückgescrollt
    pub bottom: bool,
    /// Zuletzt an die Sitzung gegebene Größe (Spalten, Zeilen)
    size: Option<(u16, u16)>,
    /// Der Mausknopf drückte lokal (markieren, einfügen), nicht für das Programm
    press_local: bool,
    /// Ziehen markiert gerade
    selecting: bool,
    /// Gedrückte Knöpfe, die das Programm gemeldet bekam: das Loslassen bekommt es auch
    reported: Vec<PointerButton>,
    /// Rest des Mausrads unter einer Zeile
    wheel: f32,
    /// Umschalter am Ende des letzten Bildes
    mods: Modifiers,
    /// Ab hier blinkt der Cursor (nach jeder Eingabe neu, damit er beim Tippen zu sehen ist)
    blink_from: f64,
    /// Breiten von Zeichen außerhalb ASCII in `widths_for`
    widths: HashMap<char, f32>,
    widths_for: Option<FontId>,
    /// Puffer für die Zellen des Bildes
    cells: Vec<(Point, Cell)>,
    /// Wie lange das letzte Bild das Terminal gesperrt hielt (Messung)
    pub(crate) lock_held: std::time::Duration,
}

/// Lädt eine andere Schrift als die des Terminals unter ihrem Namen (fett mit `_bold`), einmal je
/// Name und egui-Kontext: `frameject::fonts::apply` baut die Schriften neu, sie gelten ab dem nächsten
/// Bild. Gibt es die Schrift auf diesem PC nicht, bleibt es bei der des Terminals.
fn load_font(ctx: &egui::Context, family: &FontFamily) {
    let FontFamily::Name(name) = family else { return };
    if ctx.fonts(|f| f.definitions().families.contains_key(family)) {
        return;
    }
    let tried = egui::Id::unique(("term-font-tried", name.as_ref()));
    if ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<bool>(tried), true)) {
        return;
    }
    if frameject::fonts::apply(ctx, name, name) {
        ctx.request_repaint();
    }
}

/// Schrift normal und fett. Eine Familie, die egui nicht kennt, wird zu der des Terminals, fehlt
/// auch die, zu Monospace.
fn fonts(ctx: &egui::Context, look: &Look) -> (FontId, FontId) {
    load_font(ctx, &look.font.family);
    ctx.fonts(|f| {
        let known = |family: &FontFamily| f.definitions().families.contains_key(family);
        let family = [look.font.family.clone(), FontFamily::Name(TERMINAL.into())].into_iter().find(|fam| known(fam)).unwrap_or(FontFamily::Monospace);
        let bold = match &family {
            FontFamily::Name(n) => Some(FontFamily::Name(format!("{n}_bold").into())).filter(|b| known(b)),
            _ => None,
        };
        let bold = bold.unwrap_or_else(|| family.clone());
        (FontId::new(look.font.size, family), FontId::new(look.font.size, bold))
    })
}

/// Zeichenmaß und Vorschub der Schrift. Das Maß ist auf ganze Pixel gerundet, damit Zeilen und
/// Spalten ohne Fugen aneinanderstoßen; den Rest gleicht der Zeichenabstand aus.
fn metrics(ctx: &egui::Context, font: &FontId) -> (Vec2, f32) {
    let ppp = ctx.pixels_per_point();
    let (advance, height) = ctx.fonts_mut(|f| (f.glyph_width(font, 'M'), f.row_height(font)));
    let w = (advance * ppp).round().max(1.0) / ppp;
    let h = (height * ppp).ceil().max(1.0) / ppp;
    (vec2(w, h), advance)
}

/// Größe einer Zelle in Punkten
#[cfg_attr(not(test), allow(dead_code))]
pub fn cell_size(ctx: &egui::Context, look: &Look) -> Vec2 {
    metrics(ctx, &fonts(ctx, look).0).0
}

fn has_selection(term: &Term<Events>) -> bool {
    term.selection.as_ref().is_some_and(|s| !s.is_empty())
}

/// Markierung in die Zwischenablage (Zeilenenden wie unter Windows) und aufheben
fn copy(ctx: &egui::Context, term: &mut Term<Events>) {
    if let Some(text) = term.selection_to_string().filter(|t| !t.is_empty()) {
        ctx.copy_text(text.replace("\r\n", "\n").replace('\n', "\r\n"));
    }
    term.selection = None;
}

/// Mausrad als Meldung an das Programm (Knopf 64 hoch, 65 runter)
fn wheel_bytes(up: bool, col: u16, row: u16, mods: Modifiers, mode: TermMode) -> Vec<u8> {
    let b = if up { 64 } else { 65 } | if mods.alt { 8 } else { 0 } | if mods.ctrl { 16 } else { 0 };
    let (x, y) = (u32::from(col) + 1, u32::from(row) + 1);
    if mode.contains(TermMode::SGR_MOUSE) {
        format!("\x1b[<{b};{x};{y}M").into_bytes()
    } else {
        vec![0x1b, b'[', b'M', (32 + b) as u8, (32 + x.min(223)) as u8, (32 + y.min(223)) as u8]
    }
}

/// Raster des Bildes: Ursprung, Zellmaß und Größe in Zellen
#[derive(Clone, Copy)]
struct Grid {
    origin: Pos2,
    cell: Vec2,
    cols: u16,
    rows: u16,
}

impl Grid {
    /// Zelle unter `pos` (am Rand die letzte), dazu die Hälfte der Zelle und Spalte/Zeile im Bild
    fn at(&self, pos: Pos2, display_offset: usize) -> (Point, Side, (u16, u16)) {
        let x = ((pos.x - self.origin.x) / self.cell.x).max(0.0);
        let y = ((pos.y - self.origin.y) / self.cell.y).max(0.0);
        let col = (x as usize).min(usize::from(self.cols) - 1);
        let row = (y as usize).min(usize::from(self.rows) - 1);
        let side = if x - (col as f32) < 0.5 { Side::Left } else { Side::Right };
        (Point::new(Line(row as i32 - display_offset as i32), Column(col)), side, (col as u16, row as u16))
    }
}

/// Zeichnet das Terminal in `rect` und verarbeitet die Eingaben dieses Bildes. Ändert sich die
/// Größe in Zellen, bekommt die Sitzung sie mit.
pub fn show(ui: &mut Ui, shell: &Shell, state: &mut ViewState, rect: Rect, look: &Look) -> Response {
    let ctx = ui.ctx().clone();
    let (font, bold) = fonts(&ctx, look);
    let (cell, advance) = metrics(&ctx, &font);
    let ppp = ctx.pixels_per_point();
    let origin = pos2((rect.min.x * ppp).round() / ppp, (rect.min.y * ppp).round() / ppp);
    let fit = |len: f32, step: f32| (len / step).floor().clamp(0.0, f32::from(u16::MAX)) as u16;
    let (cols, rows) = (fit(rect.width(), cell.x), fit(rect.height(), cell.y));
    let (cols, rows) = if cols >= MIN_SIZE.0 && rows >= MIN_SIZE.1 {
        if state.size != Some((cols, rows)) {
            shell.resize(cols, rows);
            state.size = Some((cols, rows));
        }
        (cols, rows)
    } else {
        // Zu klein (minimiert, eingeklappt, mitten im Layout): Größe bleibt, gezeichnet wird, was
        // hineinpasst
        let term = shell.term();
        (term.columns().clamp(1, usize::from(u16::MAX)) as u16, term.screen_lines().clamp(1, usize::from(u16::MAX)) as u16)
    };
    let grid = Grid { origin, cell, cols, rows };

    let id = ui.scope_id().with("terminal");
    let response = ui.interact(rect, id, Sense::click_and_drag());
    if std::mem::take(&mut state.request_focus) || response.is_pointer_button_down_on() {
        response.request_focus();
    }
    let (events, mods, time, pressed) = ui.input(|i| (i.events.clone(), i.modifiers, i.time, i.pointer.any_pressed()));
    if response.has_focus() && pressed && !response.contains_pointer() {
        response.surrender_focus();
    }
    let focused = response.has_focus();
    if focused {
        // Sonst nähme egui Tab, Pfeile und Esc für die eigene Fokussteuerung
        ui.memory_mut(|m| m.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true }));
    }
    if response.hovered() {
        ctx.set_cursor_icon(CursorIcon::Text);
    }

    // Nur kurz halten: Eingaben verarbeiten und den sichtbaren Teil kopieren, solange wartet die Ausgabe
    let mut term = shell.term();
    let locked = std::time::Instant::now();
    let mode = *term.mode();
    let mut out = Vec::new();
    // Tasten, Text und Einfügen: ans Ende springen, Markierung weg
    let mut typed = false;
    if focused {
        // Buchstabe nach Alt+Buchstabe, kommt unter Windows noch als Text
        let mut alt_letter: Option<u8> = None;
        // Strg+Einfg: kommt als Event::Copy samt der Taste (window.rs), kopiert nur und schickt
        // ohne Markierung nichts, anders als Strg+C
        let ctrl_insert = events.iter().any(|e| matches!(e, Event::Key { key: Key::Insert, pressed: true, modifiers, .. } if modifiers.ctrl));
        // Was das Terminal genommen hat, sieht danach niemand mehr (Tastenkürzel, Textfelder)
        let mut used = vec![true; events.len()];
        // Umschalter beim jeweiligen Ereignis: `mods` gilt erst am Ende des Bildes. Ändern sie sich
        // darin, gilt bis dahin noch der Stand des letzten
        let mut now = if events.iter().any(|e| matches!(e, Event::ModifiersChanged(_))) { state.mods } else { mods };
        for (e, used) in events.iter().zip(used.iter_mut()) {
            match e {
                Event::ModifiersChanged(m) => {
                    now = *m;
                    *used = false;
                    continue;
                }
                Event::Key { modifiers: m, .. } => now = *m,
                _ => {}
            }
            let after_alt = alt_letter.take();
            match e {
                // Gehört zum Event::Copy daneben
                Event::Key { key: Key::Insert, pressed: true, modifiers: m, .. } if m.ctrl => {}
                Event::Key { key, pressed: true, modifiers: m, .. } => {
                    if m.shift && !m.ctrl && !m.alt && matches!(key, Key::PageUp | Key::PageDown) {
                        term.scroll_display(if *key == Key::PageUp { Scroll::PageUp } else { Scroll::PageDown });
                        continue;
                    }
                    match key_action(*key, *m, has_selection(&term), mode) {
                        KeyAction::Send(bytes) => {
                            if let [0x1b, c] = bytes[..] {
                                alt_letter = (m.alt && !m.ctrl && c.is_ascii_alphabetic()).then_some(c);
                            }
                            out.extend(bytes);
                            typed = true;
                        }
                        KeyAction::Copy => copy(&ctx, &mut term),
                        // Der Inhalt kommt im nächsten Bild als Event::Paste
                        KeyAction::Paste => ctx.send_viewport_cmd(ViewportCommand::RequestPaste),
                        KeyAction::Nothing => *used = false,
                    }
                }
                Event::Text(text) => {
                    if !after_alt.is_some_and(|c| text.eq_ignore_ascii_case(&(c as char).to_string())) {
                        // Alt ohne Strg (also nicht AltGr) vor einem Zeichen ohne eigene Folge (Alt+.
                        // in der bash, Alt+1): ESC davor wie bei Alt+Buchstabe
                        if now.alt && !now.ctrl {
                            out.push(0x1b);
                        }
                        out.extend(text_bytes(text));
                        typed = true;
                    }
                }
                Event::Paste(text) => {
                    out.extend(paste_bytes(text, mode.contains(TermMode::BRACKETED_PASTE)));
                    typed = true;
                }
                // Strg+C (oder Strg+Einfg): mit Markierung kopieren, sonst Strg+C an das Programm
                Event::Copy => {
                    if has_selection(&term) {
                        copy(&ctx, &mut term);
                    } else if now.ctrl && !ctrl_insert {
                        out.push(3);
                        typed = true;
                    }
                }
                // Strg+X oder Umschalt+Entf, beides an das Programm
                Event::Cut => {
                    if now.ctrl {
                        out.push(0x18);
                    } else if let KeyAction::Send(bytes) = key_action(Key::Delete, now, false, mode) {
                        out.extend(bytes);
                    }
                    typed = true;
                }
                _ => *used = false,
            }
        }
        ui.input_mut(|i| {
            if i.events.len() == used.len() {
                let mut keep = used.iter().map(|u| !u);
                i.events.retain(|_| keep.next().unwrap_or(true));
            }
        });
    }
    state.mods = mods;
    if typed {
        term.selection = None;
        term.scroll_display(Scroll::Bottom);
        state.blink_from = time;
    }

    // Maus: meldet das Programm sie an, bekommt es die Knöpfe, außer mit Umschalt
    let reporting = mode.intersects(TermMode::MOUSE_MODE);
    for e in &events {
        let Event::PointerButton { pos, button, pressed, modifiers } = e else { continue };
        let (_, _, (col, row)) = grid.at(*pos, term.grid().display_offset());
        if *pressed && response.contains_pointer() {
            state.press_local = !reporting || modifiers.shift;
            if !state.press_local {
                if let Some(bytes) = mouse_bytes(*button, true, col, row, *modifiers, mode) {
                    out.extend(bytes);
                    state.reported.push(*button);
                }
            }
        } else if !*pressed && state.reported.contains(button) {
            state.reported.retain(|b| b != button);
            let unshifted = Modifiers { shift: false, ..*modifiers };
            if let Some(bytes) = mouse_bytes(*button, false, col, row, unshifted, mode) {
                out.extend(bytes);
            }
        }
    }
    if state.press_local {
        local_mouse(&ctx, &response, &mut term, state, grid);
    }
    if response.contains_pointer() {
        for e in &events {
            let Event::MouseWheel { unit, delta, modifiers, .. } = e else { continue };
            let lines = match unit {
                egui::MouseWheelUnit::Line => delta.y * WHEEL_LINES,
                egui::MouseWheelUnit::Point => delta.y / cell.y,
                egui::MouseWheelUnit::Page => delta.y * f32::from(grid.rows),
            };
            // Ein Programm mit Mausmeldung bekommt je Raste ein Ereignis und scrollt selbst mehrere Zeilen
            let report = reporting && !modifiers.shift;
            state.wheel += if report { lines / WHEEL_LINES } else { lines };
            let n = state.wheel.trunc();
            state.wheel -= n;
            let n = n as i32;
            if n == 0 {
                continue;
            }
            let up = n > 0;
            if report {
                if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                    let (_, _, (col, row)) = grid.at(pos, term.grid().display_offset());
                    for _ in 0..n.unsigned_abs().min(50) {
                        out.extend(wheel_bytes(up, col, row, *modifiers, mode));
                    }
                }
            } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) && !modifiers.shift {
                // Vollbildprogramm ohne Mausmeldung (less, man): Pfeiltasten wie im Windows-Terminal
                let key = if up { Key::ArrowUp } else { Key::ArrowDown };
                if let KeyAction::Send(bytes) = key_action(key, Modifiers::NONE, false, mode) {
                    for _ in 0..n.unsigned_abs().min(50) {
                        out.extend_from_slice(&bytes);
                    }
                }
            } else {
                term.scroll_display(Scroll::Delta(n));
            }
        }
    }
    if !out.is_empty() {
        shell.write(&out);
    }

    state.bottom = term.grid().display_offset() == 0;
    state.focused = focused;
    let blink_on = if look.blink && focused {
        let t = (time - state.blink_from).max(0.0);
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(BLINK - t % BLINK));
        (t / BLINK) as u64 % 2 == 0
    } else {
        true
    };
    let snap = Snapshot::take(&term, std::mem::take(&mut state.cells));
    drop(term);
    state.lock_held = locked.elapsed();

    if state.widths_for.as_ref() != Some(&font) {
        state.widths.clear();
        state.widths_for = Some(font.clone());
    }
    let paint = Paint { ctx: &ctx, look, font, bold, advance, grid, focused, cursor_on: blink_on };
    paint.draw(&ui.painter_at(rect), &snap, rect, &mut state.widths);
    state.cells = snap.cells;
    response
}

/// Markieren, Doppel- und Dreifachklick, Rechtsklick
fn local_mouse(ctx: &egui::Context, response: &Response, term: &mut Term<Events>, state: &mut ViewState, grid: Grid) {
    let offset = |term: &Term<Events>| term.grid().display_offset();
    if response.drag_started_by(PointerButton::Primary) {
        if let Some(start) = ctx.input(|i| i.pointer.press_origin()) {
            let (point, side, _) = grid.at(start, offset(term));
            term.selection = Some(Selection::new(SelectionType::Simple, point, side));
            state.selecting = true;
        }
    }
    if state.selecting && response.dragged_by(PointerButton::Primary) {
        if let Some(pos) = response.interact_pointer_pos() {
            // Über den Rand hinaus gezogen: mitscrollen
            let bottom = grid.origin.y + f32::from(grid.rows) * grid.cell.y;
            if pos.y < grid.origin.y || pos.y > bottom {
                term.scroll_display(Scroll::Delta(if pos.y < grid.origin.y { 1 } else { -1 }));
                ctx.request_repaint();
            }
            let (point, side, _) = grid.at(pos, offset(term));
            if let Some(s) = &mut term.selection {
                s.update(point, side);
            }
        }
    }
    if response.drag_stopped() {
        state.selecting = false;
    }
    let pos = response.interact_pointer_pos();
    if let Some(pos) = pos.filter(|_| response.triple_clicked() || response.double_clicked()) {
        let ty = if response.triple_clicked() { SelectionType::Lines } else { SelectionType::Semantic };
        let (point, side, _) = grid.at(pos, offset(term));
        term.selection = Some(Selection::new(ty, point, side));
    } else if response.clicked() {
        term.selection = None;
    }
    if response.secondary_clicked() {
        if has_selection(term) {
            copy(ctx, term);
        } else {
            ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
        }
    }
}

fn rgb(c: Rgb) -> Color32 {
    Color32::from_rgb(c.r, c.g, c.b)
}

fn dim(c: Color32) -> Color32 {
    let f = |v: u8| (u16::from(v) * 2 / 3) as u8;
    Color32::from_rgb(f(c.r()), f(c.g()), f(c.b()))
}

/// Farbe einer Zelle: vom Programm gesetzte Palette (OSC 4) vor den Farben der Verbindung
fn colour(c: Color, bold: bool, look: &Look, colors: &Colors) -> Color32 {
    let indexed = |i: usize| -> Color32 {
        if let Some(c) = colors[i] {
            return rgb(c);
        }
        match i {
            0..=15 => look.colours[ANSI + 2 * (i % 8) + usize::from(i >= 8)],
            16..=231 => {
                let n = i - 16;
                let level = |v: usize| if v == 0 { 0 } else { (55 + 40 * v) as u8 };
                Color32::from_rgb(level(n / 36), level(n / 6 % 6), level(n % 6))
            }
            _ => {
                let v = (8 + 10 * (i.min(255) - 232)) as u8;
                Color32::from_rgb(v, v, v)
            }
        }
    };
    // Fett hellt die acht Grundfarben auf, wie bei PuTTY
    let brighter = |i: usize| if bold && i < 8 { i + 8 } else { i };
    match c {
        Color::Spec(c) => rgb(c),
        Color::Indexed(i) => indexed(brighter(usize::from(i))),
        Color::Named(n) => {
            let i = n as usize;
            match n {
                NamedColor::Foreground if bold => colors[NamedColor::BrightForeground].map_or(look.colours[FG_BOLD], rgb),
                NamedColor::Foreground => colors[n].map_or(look.colours[FG], rgb),
                NamedColor::Background => colors[n].map_or(look.colours[BG], rgb),
                NamedColor::Cursor => colors[n].map_or(look.colours[CURSOR], rgb),
                NamedColor::BrightForeground => colors[n].map_or(look.colours[FG_BOLD], rgb),
                NamedColor::DimForeground => colors[n].map_or_else(|| dim(look.colours[FG]), rgb),
                _ if i < 16 => indexed(brighter(i)),
                // DimBlack bis DimWhite
                _ if (259..267).contains(&i) => colors[n].map_or_else(|| dim(indexed(i - 259)), rgb),
                _ => look.colours[FG],
            }
        }
    }
}

/// Art eines Textlaufs: was sich darin nicht ändern darf. Unterstrichen und durchgestrichen
/// zeichnet das Terminal selbst ([`Lines`]): egui setzt die Unterstreichung an den unteren Rand der
/// Schrift, wo sie die nächste Zeile berührt.
#[derive(Clone, Copy, PartialEq)]
struct Style {
    fg: Color32,
    bold: bool,
    italic: bool,
}

/// Läufe einer Zeile: ab Spalte bis vor Spalte in einer Farbe
#[derive(Default)]
struct Lines {
    bg: Vec<(usize, usize, Color32)>,
    underline: Vec<(usize, usize, Color32)>,
    strike: Vec<(usize, usize, Color32)>,
}

/// Verlängert den letzten Lauf um Spalte `col` oder beginnt einen neuen
fn extend(runs: &mut Vec<(usize, usize, Color32)>, col: usize, c: Color32) {
    match runs.last_mut() {
        Some((_, to, last)) if *to == col && *last == c => *to = col + 1,
        _ => runs.push((col, col + 1, c)),
    }
}

/// Was das Bild aus dem Terminal braucht, unter der Sperre kopiert: gesetzt und gezeichnet wird
/// danach, damit die Ausgabe nicht auf das Layout wartet (wie bei alacritty)
struct Snapshot {
    cells: Vec<(Point, Cell)>,
    selection: Option<SelectionRange>,
    cursor: RenderableCursor,
    colors: Colors,
    display_offset: usize,
}

impl Snapshot {
    /// `cells` ist der Puffer des letzten Bildes, damit nicht jedes Bild neu anlegt
    fn take(term: &Term<Events>, mut cells: Vec<(Point, Cell)>) -> Snapshot {
        let content = term.renderable_content();
        cells.clear();
        cells.extend(content.display_iter.map(|item| (item.point, item.cell.clone())));
        Snapshot { cells, selection: content.selection, cursor: content.cursor, colors: *content.colors, display_offset: content.display_offset }
    }
}

/// Was zum Zeichnen eines Bildes feststeht
struct Paint<'a> {
    ctx: &'a egui::Context,
    look: &'a Look,
    font: FontId,
    bold: FontId,
    advance: f32,
    grid: Grid,
    focused: bool,
    /// Cursor in dieser Blinkphase sichtbar
    cursor_on: bool,
}

/// Eine Zeile im Aufbau: ein Text ab `col` mit Abschnitten je [`Style`]
struct Run {
    col: usize,
    job: LayoutJob,
    style: Style,
    /// Leerzeichen, die erst mit dem nächsten sichtbaren Zeichen hineinkommen
    spaces: usize,
}

impl Paint<'_> {
    fn format(&self, s: Style) -> TextFormat {
        TextFormat {
            font_id: if s.bold { self.bold.clone() } else { self.font.clone() },
            extra_letter_spacing: self.grid.cell.x - self.advance,
            color: s.fg,
            italics: s.italic,
            ..Default::default()
        }
    }

    fn close_section(job: &mut LayoutJob, format: TextFormat) {
        let start: usize = job.sections.last().map_or(0, |s| s.byte_range.end.into());
        if start < job.text.len() {
            job.sections.push(LayoutSection { leading_space: 0.0, wrap_indent: 0.0, byte_range: ByteIndex(start)..ByteIndex(job.text.len()), format });
        }
    }

    fn finish(&self, run: Option<Run>, y: f32, texts: &mut Vec<(Pos2, Arc<Galley>)>) {
        let Some(mut run) = run else { return };
        Self::close_section(&mut run.job, self.format(run.style));
        if run.job.text.is_empty() {
            return;
        }
        let galley = self.ctx.fonts_mut(|f| f.layout_job(run.job));
        texts.push((pos2(self.grid.origin.x + run.col as f32 * self.grid.cell.x, y), galley));
    }

    /// Passt `c` ins Raster der Schrift? Sonst steht es einzeln.
    fn fits(&self, c: char, widths: &mut HashMap<char, f32>) -> bool {
        if c.is_ascii() {
            return true;
        }
        let w = *widths.entry(c).or_insert_with(|| self.ctx.fonts_mut(|f| f.glyph_width(&self.font, c)));
        (w - self.advance).abs() < 0.05
    }

    /// Eine fertige Zeile: Hintergründe, dann Text. Jede Zeile hat ihren eigenen Ausschnitt und wird
    /// so ein eigenes Primitiv, der Renderer rastert dann nur geänderte Zeilen neu.
    fn paint_row(&self, painter: &egui::Painter, y: f32, lines: &mut Lines, texts: &mut Vec<(Pos2, Arc<Galley>)>) {
        let (cw, ch) = (self.grid.cell.x, self.grid.cell.y);
        let row = Rect::from_min_size(pos2(self.grid.origin.x, y), vec2(f32::from(self.grid.cols) * cw, ch));
        let painter = painter.with_clip_rect(row.intersect(painter.clip_rect()));
        let ppp = self.ctx.pixels_per_point();
        let px = 1.0 / ppp;
        let thick = (self.font.size / 14.0 * ppp).round().max(1.0) / ppp;
        let at = |share: f32| y + (ch * share * ppp).round() / ppp;
        let fill = |runs: &mut Vec<(usize, usize, Color32)>, top: f32, height: f32| {
            for (from, to, c) in runs.drain(..) {
                painter.rect_filled(Rect::from_min_size(pos2(self.grid.origin.x + from as f32 * cw, top), vec2((to - from) as f32 * cw, height)), 0.0, c);
            }
        };
        fill(&mut lines.bg, y, ch);
        for (pos, galley) in texts.drain(..) {
            painter.galley(pos, galley, self.look.colours[FG]);
        }
        // Unter der Grundlinie, über den Unterlängen der nächsten Zeile
        fill(&mut lines.underline, at(0.86).min(y + ch - thick - px), thick);
        fill(&mut lines.strike, at(0.5), thick);
    }

    fn draw(&self, painter: &egui::Painter, snap: &Snapshot, rect: Rect, widths: &mut HashMap<char, f32>) {
        let (colors, offset) = (&snap.colors, snap.display_offset as i32);
        let default_bg = colour(Color::Named(NamedColor::Background), false, self.look, colors);
        let cursor = snap.cursor;
        let cursor_shown = cursor.shape != CursorShape::Hidden && self.cursor_on;
        let block = cursor_shown && self.focused && self.look.cursor == 0;
        let (cw, ch) = (self.grid.cell.x, self.grid.cell.y);
        let x_of = |col: usize| self.grid.origin.x + col as f32 * cw;
        // Ränder neben dem Gitter; im Gitter deckt jede Zelle ihren Hintergrund selbst, jedes Pixel
        // wird so nur einmal gefüllt
        let end = self.grid.origin + vec2(f32::from(self.grid.cols) * cw, f32::from(self.grid.rows) * ch);
        for margin in [
            Rect::from_min_max(rect.min, pos2(self.grid.origin.x, rect.max.y)),
            Rect::from_min_max(pos2(end.x, rect.min.y), rect.max),
            Rect::from_min_max(pos2(self.grid.origin.x, rect.min.y), pos2(end.x, self.grid.origin.y)),
            Rect::from_min_max(pos2(self.grid.origin.x, end.y), pos2(end.x, rect.max.y)),
        ] {
            if margin.is_positive() {
                painter.rect_filled(margin, 0.0, default_bg);
            }
        }

        let mut texts: Vec<(Pos2, Arc<Galley>)> = Vec::new();
        let mut lines = Lines::default();
        let mut row = i32::MIN;
        let mut y = 0.0;
        let mut run: Option<Run> = None;
        for (point, cell) in &snap.cells {
            let r = point.line.0 + offset;
            if r != row {
                self.finish(run.take(), y, &mut texts);
                self.paint_row(painter, y, &mut lines, &mut texts);
                row = r;
                y = self.grid.origin.y + r as f32 * ch;
            }
            let col = point.column.0;
            let flags = cell.flags;
            let bold = flags.contains(Flags::BOLD);
            let mut fg = colour(cell.fg, bold, self.look, colors);
            let mut bg = colour(cell.bg, false, self.look, colors);
            if flags.contains(Flags::DIM) {
                fg = dim(fg);
            }
            let selected = snap.selection.is_some_and(|s| s.contains(*point));
            if flags.contains(Flags::INVERSE) != selected {
                std::mem::swap(&mut fg, &mut bg);
            }
            if flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            if block && *point == cursor.point {
                fg = self.look.colours[CURSOR_TEXT];
                bg = self.look.colours[CURSOR];
            }
            extend(&mut lines.bg, col, bg);
            if flags.intersects(Flags::ALL_UNDERLINES) {
                extend(&mut lines.underline, col, fg);
            }
            if flags.contains(Flags::STRIKEOUT) {
                extend(&mut lines.strike, col, fg);
            }
            // Text
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let style = Style { fg, bold, italic: flags.contains(Flags::ITALIC) };
            let c = cell.c;
            if c == ' ' || c == '\t' {
                if let Some(run) = &mut run {
                    run.spaces += 1;
                }
                continue;
            }
            let wide = flags.contains(Flags::WIDE_CHAR);
            if wide || !self.fits(c, widths) {
                // Einzeln, mittig in seinen Zellen
                self.finish(run.take(), y, &mut texts);
                let mut job = LayoutJob::default();
                job.append(&c.to_string(), 0.0, self.format(style));
                let galley = self.ctx.fonts_mut(|f| f.layout_job(job));
                let room = if wide { 2.0 * cw } else { cw };
                let x = x_of(col) + ((room - galley.size().x) / 2.0).max(0.0);
                texts.push((pos2(x, y), galley));
                continue;
            }
            let r = run.get_or_insert_with(|| Run { col, job: LayoutJob::default(), style, spaces: 0 });
            if r.spaces > 0 {
                // Leerzeichen sieht man nicht, sie gehören zum laufenden Abschnitt
                r.job.text.extend(std::iter::repeat_n(' ', r.spaces));
                r.spaces = 0;
            }
            if r.style != style {
                Self::close_section(&mut r.job, self.format(r.style));
                r.style = style;
            }
            r.job.text.push(c);
            if let Some(extra) = cell.zerowidth() {
                r.job.text.extend(extra.iter());
            }
        }
        self.finish(run.take(), y, &mut texts);
        self.paint_row(painter, y, &mut lines, &mut texts);

        // Cursor, sofern im Bild; der Block steckt schon in den Farben der Zelle
        let cursor_row = cursor.point.line.0 + offset;
        if !cursor_shown || block || !(0..i32::from(self.grid.rows)).contains(&cursor_row) {
            return;
        }
        let at = pos2(x_of(cursor.point.column.0), self.grid.origin.y + cursor_row as f32 * ch);
        let colour = self.look.colours[CURSOR];
        let px = 1.0 / self.ctx.pixels_per_point();
        let shape = if !self.focused {
            painter.rect_stroke(Rect::from_min_size(at, vec2(cw, ch)).shrink(px / 2.0), 0.0, Stroke::new(px, colour), egui::StrokeKind::Inside);
            return;
        } else if self.look.cursor == 1 {
            let h = (ch * 0.12).max(px * 2.0);
            Rect::from_min_size(pos2(at.x, at.y + ch - h), vec2(cw, h))
        } else {
            Rect::from_min_size(at, vec2((cw * 0.12).max(px * 2.0), ch))
        };
        painter.rect_filled(shape, 0.0, colour);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::grid::Dimensions;
    use egui::{pos2, vec2, Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, OutputCommand, PointerButton, Pos2, TouchPhase, ViewportCommand, ViewportId};

    /// egui ohne Fenster mit einer Demo-Sitzung, dahinter ein Knopf, der Tab-Fokus fangen könnte
    struct Harness {
        ctx: egui::Context,
        shell: Shell,
        state: ViewState,
        look: Look,
        rect: Rect,
        id: Option<egui::Id>,
    }

    struct Frame {
        copied: Vec<String>,
        commands: Vec<ViewportCommand>,
    }

    impl Harness {
        fn new(output: &[u8]) -> Harness {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx, "");
            let rect = Rect::from_min_size(pos2(10.0, 30.0), vec2(800.0, 400.0));
            let mut h = Harness { ctx, shell: Shell::demo((80, 24), output), state: ViewState::default(), look: Look::from_settings(&PuttySettings::default()), rect, id: None };
            // Schriften gelten ab dem zweiten Bild
            h.frame(vec![]);
            h.frame(vec![]);
            h
        }

        /// Ein Bild; `modifiers` gelten wie bei egui-winit ab dem Anfang des Bildes
        fn frame_with(&mut self, events: Vec<Event>, modifiers: Modifiers) -> Frame {
            let events = std::iter::once(Event::ModifiersChanged(modifiers)).chain(events).collect();
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 600.0))), events, ..Default::default() };
            let (shell, state, look, rect) = (&self.shell, &mut self.state, &self.look, self.rect);
            let mut id = None;
            let out = self.ctx.run_ui(raw, |ui| {
                id = Some(show(ui, shell, state, rect, look).id);
                let _ = ui.put(Rect::from_min_size(pos2(850.0, 500.0), vec2(60.0, 20.0)), egui::Button::new("x"));
            });
            self.id = id;
            let mut out = out;
            out.textures_delta.clear();
            let copied = out.platform_output.commands.iter().filter_map(|c| if let OutputCommand::CopyText(t) = c { Some(t.clone()) } else { None }).collect();
            let commands = out.viewport_output.get(&ViewportId::ROOT).map(|v| v.commands.clone()).unwrap_or_default();
            Frame { copied, commands }
        }

        fn frame(&mut self, events: Vec<Event>) -> Frame {
            self.frame_with(events, Modifiers::NONE)
        }

        fn cell(&self) -> Vec2 {
            cell_size(&self.ctx, &self.look)
        }

        /// Punkt in Zeile `row`, `col` in Zellbreiten (4.5: Mitte der fünften Zelle)
        fn at(&self, col: f32, row: usize) -> Pos2 {
            let c = self.cell();
            self.rect.min + vec2(col * c.x, (row as f32 + 0.5) * c.y)
        }

        fn button(&mut self, button: PointerButton, pos: Pos2, pressed: bool, modifiers: Modifiers) -> Frame {
            self.frame_with(vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers }], modifiers)
        }

        fn click(&mut self, pos: Pos2) {
            self.button(PointerButton::Primary, pos, true, Modifiers::NONE);
            self.button(PointerButton::Primary, pos, false, Modifiers::NONE);
        }

        fn focused(&self) -> bool {
            self.ctx.memory(|m| m.has_focus(self.id.unwrap()))
        }

        fn key(key: Key, modifiers: Modifiers) -> Event {
            Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.button(PointerButton::Primary, from, true, Modifiers::NONE);
            let mid = from + (to - from) / 2.0;
            self.frame(vec![Event::PointerMoved(mid)]);
            self.frame(vec![Event::PointerMoved(to)]);
            self.button(PointerButton::Primary, to, false, Modifiers::NONE);
        }
    }

    fn lines(n: usize) -> Vec<u8> {
        (1..=n).map(|i| format!("Zeile {i}\r\n")).collect::<String>().into_bytes()
    }

    #[test]
    fn look_from_putty_settings() {
        let mut s = PuttySettings::default();
        let look = Look::from_settings(&s);
        assert_eq!(look.font.family, FontFamily::Name("terminal".into()));
        assert!((look.font.size - 10.0 * 96.0 / 72.0).abs() < 0.01);
        assert_eq!(look.colours[0], Color32::from_rgb(187, 187, 187));
        assert_eq!((look.cursor, look.blink), (0, false));
        s.font = String::new();
        s.font_size = 12;
        s.colours = vec![[1, 2, 3]];
        s.cursor_type = 2;
        s.cursor_blink = true;
        let look = Look::from_settings(&s);
        assert_eq!(look.font.family, FontFamily::Name("terminal".into()));
        assert!((look.font.size - 16.0).abs() < 0.01);
        assert_eq!(look.colours[0], Color32::from_rgb(1, 2, 3));
        // Fehlende Farben von PuTTY
        assert_eq!(look.colours[5], Color32::from_rgb(0, 255, 0));
        assert_eq!((look.cursor, look.blink), (2, true));
        s.font = "Lucida Console".into();
        assert_eq!(Look::from_settings(&s).font.family, FontFamily::Name("Lucida Console".into()));
    }

    /// Eine eigene Schrift aus den Einstellungen wird beim ersten Bild geladen und gilt ab dem
    /// nächsten, normal und fett; eine, die es nicht gibt, wird einmal versucht, dann bleibt es bei
    /// der des Terminals
    #[test]
    fn custom_font_is_loaded_once() {
        let mut h = Harness::new(b"");
        let known = |h: &Harness, n: &str| h.ctx.fonts(|f| f.definitions().families.contains_key(&FontFamily::Name(n.into())));
        // Consolas bringt jedes Windows mit
        h.look = Look::from_settings(&PuttySettings { font: "Consolas".into(), ..Default::default() });
        assert!(!known(&h, "Consolas"));
        h.frame(vec![]);
        h.frame(vec![]);
        assert!(known(&h, "Consolas") && known(&h, "Consolas_bold"));
        let (normal, bold) = fonts(&h.ctx, &h.look);
        assert_eq!((normal.family, bold.family), (FontFamily::Name("Consolas".into()), FontFamily::Name("Consolas_bold".into())));
        let missing = "Gibt Es Nicht 4711";
        h.look = Look::from_settings(&PuttySettings { font: missing.into(), ..Default::default() });
        h.frame(vec![]);
        let defs = h.ctx.fonts(|f| f.definitions().families.len());
        h.frame(vec![]);
        h.frame(vec![]);
        assert!(!known(&h, missing));
        assert_eq!(h.ctx.fonts(|f| f.definitions().families.len()), defs, "nicht in jedem Bild neu versucht");
        assert_eq!(fonts(&h.ctx, &h.look).0.family, FontFamily::Name(TERMINAL.into()));
    }

    #[test]
    fn view_resizes_shell_to_rect() {
        let h = Harness::new(b"");
        let c = h.cell();
        assert!(c.x > 4.0 && c.y > 8.0, "{c:?}");
        let want = ((800.0 / c.x).floor() as usize, (400.0 / c.y).floor() as usize);
        assert_ne!(want, (80, 24));
        let term = h.shell.term();
        assert_eq!((term.columns(), term.screen_lines()), want);
    }

    #[test]
    fn tiny_rect_keeps_size() {
        // Minimiert, eingeklappt oder mitten im Layout: die Sitzung behält ihre Größe
        let mut h = Harness::new(&lines(50));
        let size = |h: &Harness| {
            let t = h.shell.term();
            (t.columns(), t.screen_lines())
        };
        let normal = size(&h);
        let (c, min) = (h.cell(), h.rect.min);
        for tiny in [
            Rect::from_min_size(min, Vec2::ZERO),
            Rect::from_min_size(min, vec2(c.x * 9.5, c.y * 10.0)),
            Rect::from_min_size(min, vec2(c.x * 40.0, c.y * 1.5)),
            Rect::from_min_size(min, vec2(c.x * 0.5, c.y * 0.5)),
            Rect::NOTHING,
        ] {
            h.rect = tiny;
            h.frame(vec![Event::PointerMoved(min + vec2(1.0, 1.0)), wheel(1.0, Modifiers::NONE)]);
            assert_eq!(size(&h), normal, "{tiny:?}");
        }
        // Die Mindestgröße selbst kommt an
        h.rect = Rect::from_min_size(min, vec2(c.x * 10.0 + 1.0, c.y * 2.0 + 1.0));
        h.frame(vec![]);
        assert_eq!(size(&h), (10, 2));
    }

    #[test]
    fn drag_selects_and_ctrl_c_copies() {
        let mut h = Harness::new(b"hallo welt");
        h.drag(h.at(0.2, 0), h.at(4.8, 0));
        // egui-winit macht aus Strg+C ein Event::Copy
        let f = h.frame_with(vec![Event::Copy], Modifiers::CTRL);
        assert_eq!(f.copied, vec!["hallo".to_string()]);
        assert!(h.shell.demo_input().is_empty());
        assert!(h.shell.term().selection.is_none(), "Kopieren hebt die Markierung auf");
        // Strg+C als Taste (ohne Übersetzung durch egui-winit) und über mehrere Zeilen
        h.shell.feed_demo(b"\r\nzweite");
        h.drag(h.at(6.2, 0), h.at(2.8, 1));
        let f = h.frame_with(vec![Harness::key(Key::C, Modifiers::CTRL)], Modifiers::CTRL);
        assert_eq!(f.copied, vec!["welt\r\nzwe".to_string()]);
        assert!(h.shell.demo_input().is_empty());
    }

    #[test]
    fn ctrl_c_without_selection_goes_to_shell() {
        let mut h = Harness::new(b"hallo");
        h.click(h.at(1.0, 2));
        assert!(h.focused());
        let f = h.frame_with(vec![Event::Copy], Modifiers::CTRL);
        assert!(f.copied.is_empty());
        assert_eq!(h.shell.demo_input(), vec![3]);
        h.frame_with(vec![Harness::key(Key::C, Modifiers::CTRL)], Modifiers::CTRL);
        assert_eq!(h.shell.demo_input(), vec![3]);
        // Strg+X kommt als Event::Cut und ist für nano wichtig
        h.frame_with(vec![Event::Cut], Modifiers::CTRL);
        assert_eq!(h.shell.demo_input(), vec![0x18]);
    }

    /// Strg+C schnell getippt: Drücken und Loslassen liegen im selben Bild
    #[test]
    fn ctrl_c_released_in_the_same_frame() {
        let mut h = Harness::new(b"hallo");
        h.click(h.at(1.0, 2));
        let up = || Event::ModifiersChanged(Modifiers::NONE);
        h.frame_with(vec![Event::Copy, up()], Modifiers::CTRL);
        assert_eq!(h.shell.demo_input(), vec![3]);
        h.frame_with(vec![Event::Cut, up()], Modifiers::CTRL);
        assert_eq!(h.shell.demo_input(), vec![0x18]);
    }

    /// Strg+Einfg (Event::Copy samt Taste, window.rs) kopiert nur: ohne Markierung kein ^C und
    /// auch keine Tastenfolge für Einfg
    #[test]
    fn ctrl_insert_never_sends_ctrl_c() {
        let mut h = Harness::new(b"hallo welt");
        h.click(h.at(1.0, 2));
        let ctrl_insert = || vec![Event::Copy, Harness::key(Key::Insert, Modifiers::CTRL)];
        let f = h.frame_with(ctrl_insert(), Modifiers::CTRL);
        assert!(f.copied.is_empty());
        assert!(h.shell.demo_input().is_empty(), "Strg+Einfg schickt etwas");
        h.drag(h.at(0.2, 0), h.at(4.8, 0));
        let f = h.frame_with(ctrl_insert(), Modifiers::CTRL);
        assert_eq!(f.copied, vec!["hallo".to_string()]);
        assert!(h.shell.demo_input().is_empty());
        // Strg+C bleibt ^C
        h.frame_with(vec![Event::Copy], Modifiers::CTRL);
        assert_eq!(h.shell.demo_input(), vec![3]);
    }

    #[test]
    fn keys_only_with_focus() {
        let mut h = Harness::new(b"");
        h.frame(vec![Event::Text("a".into())]);
        assert!(h.shell.demo_input().is_empty());
        h.click(h.at(1.0, 1));
        h.frame(vec![Event::Text("a".into()), Harness::key(Key::Enter, Modifiers::NONE)]);
        assert_eq!(h.shell.demo_input(), b"a\r".to_vec());
        // Klick daneben nimmt den Fokus
        h.click(pos2(950.0, 580.0));
        assert!(!h.focused());
        h.state.request_focus = true;
        h.frame(vec![]);
        assert!(h.focused());
    }

    #[test]
    fn only_used_keys_are_taken() {
        let mut h = Harness::new(b"");
        h.click(h.at(1.0, 1));
        let events = vec![Event::Text("a".into()), Harness::key(Key::F20, Modifiers::NONE), Harness::key(Key::Tab, Modifiers::NONE)];
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 600.0))), events, ..Default::default() };
        let (shell, state, look, rect) = (&h.shell, &mut h.state, &h.look, h.rect);
        let mut seen = (false, false, false);
        let mut out = h.ctx.run_ui(raw, |ui| {
            show(ui, shell, state, rect, look);
            seen = ui.input(|i| (i.key_pressed(Key::F20), i.key_pressed(Key::Tab), i.events.iter().any(|e| matches!(e, Event::Text(_)))));
        });
        out.textures_delta.clear();
        // F20 kann das Terminal nicht schicken, die Taste bleibt für andere
        assert_eq!(seen, (true, false, false));
        assert_eq!(h.shell.demo_input(), b"a\t".to_vec());
    }

    #[test]
    fn tab_key_stays_in_terminal() {
        let mut h = Harness::new(b"");
        h.click(h.at(1.0, 1));
        h.frame(vec![]);
        for key in [Key::Tab, Key::ArrowLeft, Key::ArrowDown, Key::Escape] {
            h.frame(vec![Harness::key(key, Modifiers::NONE)]);
            h.frame(vec![]);
            assert!(h.focused(), "{key:?} nimmt den Fokus");
        }
        assert_eq!(h.shell.demo_input(), b"\t\x1b[D\x1b[B\x1b".to_vec());
    }

    #[test]
    fn alt_letter_sent_once() {
        // Windows schickt zu Alt+b auch den Text "b" (WM_SYSCHAR)
        let mut h = Harness::new(b"");
        h.click(h.at(1.0, 1));
        let events = vec![Harness::key(Key::B, Modifiers::ALT), Event::Text("b".into()), Event::ModifiersChanged(Modifiers::NONE), Event::Text("c".into())];
        h.frame_with(events, Modifiers::ALT);
        assert_eq!(h.shell.demo_input(), b"\x1bbc".to_vec());
        // AltGr+Q kommt als Taste ohne Modifikatoren und als Text
        h.frame(vec![Harness::key(Key::Q, Modifiers::NONE), Event::Text("@".into())]);
        assert_eq!(h.shell.demo_input(), b"@".to_vec());
    }

    /// Alt mit einem Zeichen, das kein Buchstabe ist (bash: Alt+. holt das letzte Argument): ESC
    /// davor, genau einmal. AltGr (Strg+Alt) bleibt das reine Zeichen.
    #[test]
    fn alt_non_letter_gets_escape() {
        let mut h = Harness::new(b"");
        h.click(h.at(1.0, 1));
        h.frame_with(vec![Harness::key(Key::Period, Modifiers::ALT), Event::Text(".".into())], Modifiers::ALT);
        assert_eq!(h.shell.demo_input(), b"\x1b.".to_vec());
        h.frame_with(vec![Harness::key(Key::Num1, Modifiers::ALT), Event::Text("1".into())], Modifiers::ALT);
        assert_eq!(h.shell.demo_input(), b"\x1b1".to_vec());
        // Alt noch gedrückt, losgelassen erst im selben Bild danach
        let events = vec![Harness::key(Key::Period, Modifiers::ALT), Event::Text(".".into()), Event::ModifiersChanged(Modifiers::NONE)];
        h.frame_with(events, Modifiers::ALT);
        assert_eq!(h.shell.demo_input(), b"\x1b.".to_vec());
        let altgr = Modifiers { ctrl: true, alt: true, command: true, ..Modifiers::NONE };
        for c in ["@", "\\", "{", "}", "[", "]", "|", "~", "€"] {
            h.frame_with(vec![Harness::key(Key::Q, altgr), Event::Text(c.into())], altgr);
            assert_eq!(h.shell.demo_input(), c.as_bytes().to_vec(), "AltGr {c}");
        }
        // Ohne Alt unverändert
        h.frame(vec![Event::Text(".".into())]);
        assert_eq!(h.shell.demo_input(), b".".to_vec());
    }

    #[test]
    fn paste_from_event_or_request() {
        let mut h = Harness::new(b"");
        h.click(h.at(1.0, 1));
        // Strg+V macht egui-winit zu Event::Paste
        h.frame(vec![Event::Paste("eins\nzwei".into())]);
        assert_eq!(h.shell.demo_input(), b"eins\rzwei".to_vec());
        h.shell.feed_demo(b"\x1b[?2004h");
        h.frame(vec![Event::Paste("x".into())]);
        assert_eq!(h.shell.demo_input(), b"\x1b[200~x\x1b[201~".to_vec());
        // Strg+Umschalt+V als Taste: Inhalt kommt im nächsten Bild als Event::Paste
        let ctrl_shift = Modifiers { ctrl: true, shift: true, command: true, ..Modifiers::NONE };
        let f = h.frame_with(vec![Harness::key(Key::V, ctrl_shift)], ctrl_shift);
        assert!(f.commands.contains(&ViewportCommand::RequestPaste));
        assert!(h.shell.demo_input().is_empty());
    }

    #[test]
    fn right_click_copies_or_pastes() {
        let mut h = Harness::new(b"hallo welt");
        let f = h.button(PointerButton::Secondary, h.at(1.0, 0), true, Modifiers::NONE);
        assert!(!f.commands.contains(&ViewportCommand::RequestPaste));
        let f = h.button(PointerButton::Secondary, h.at(1.0, 0), false, Modifiers::NONE);
        assert!(f.commands.contains(&ViewportCommand::RequestPaste));
        h.drag(h.at(6.2, 0), h.at(9.8, 0));
        h.button(PointerButton::Secondary, h.at(1.0, 0), true, Modifiers::NONE);
        let f = h.button(PointerButton::Secondary, h.at(1.0, 0), false, Modifiers::NONE);
        assert_eq!(f.copied, vec!["welt".to_string()]);
        assert!(!f.commands.contains(&ViewportCommand::RequestPaste));
        assert!(h.shell.demo_input().is_empty());
    }

    #[test]
    fn double_and_triple_click_select_word_and_line() {
        let mut h = Harness::new(b"eins zwei drei");
        let p = h.at(6.5, 0);
        for _ in 0..2 {
            h.button(PointerButton::Primary, p, true, Modifiers::NONE);
            h.button(PointerButton::Primary, p, false, Modifiers::NONE);
        }
        assert_eq!(h.shell.term().selection_to_string().as_deref(), Some("zwei"));
        h.button(PointerButton::Primary, p, true, Modifiers::NONE);
        h.button(PointerButton::Primary, p, false, Modifiers::NONE);
        assert_eq!(h.shell.term().selection_to_string().as_deref().map(str::trim_end), Some("eins zwei drei"));
    }

    #[test]
    fn mouse_mode_reports_clicks_shift_selects() {
        let mut h = Harness::new(b"hallo welt\x1b[?1000h\x1b[?1006h");
        let p = h.at(4.5, 1);
        h.button(PointerButton::Primary, p, true, Modifiers::NONE);
        h.button(PointerButton::Primary, p, false, Modifiers::NONE);
        assert_eq!(h.shell.demo_input(), b"\x1b[<0;5;2M\x1b[<0;5;2m".to_vec());
        // Rechtsklick geht auch an das Programm, nicht ans Einfügen
        let f = h.button(PointerButton::Secondary, p, true, Modifiers::NONE);
        assert!(!f.commands.contains(&ViewportCommand::RequestPaste));
        let f = h.button(PointerButton::Secondary, p, false, Modifiers::NONE);
        assert!(!f.commands.contains(&ViewportCommand::RequestPaste));
        assert_eq!(h.shell.demo_input(), b"\x1b[<2;5;2M\x1b[<2;5;2m".to_vec());
        // Mit Umschalt markiert das Terminal selbst
        let (from, to) = (h.at(0.2, 0), h.at(4.8, 0));
        h.button(PointerButton::Primary, from, true, Modifiers::SHIFT);
        h.frame_with(vec![Event::PointerMoved(to)], Modifiers::SHIFT);
        h.button(PointerButton::Primary, to, false, Modifiers::SHIFT);
        assert!(h.shell.demo_input().is_empty());
        assert_eq!(h.shell.term().selection_to_string().as_deref(), Some("hallo"));
    }

    fn wheel(lines: f32, modifiers: Modifiers) -> Event {
        Event::MouseWheel { unit: MouseWheelUnit::Line, delta: vec2(0.0, lines), phase: TouchPhase::Move, source: MouseWheelSource::Wheel, modifiers }
    }

    #[test]
    fn wheel_scrolls_back_locally() {
        let mut h = Harness::new(&lines(200));
        let inside = h.at(3.0, 3);
        h.frame(vec![Event::PointerMoved(inside), wheel(1.0, Modifiers::NONE)]);
        assert_eq!(h.shell.term().grid().display_offset(), 3);
        assert!(!h.state.bottom);
        h.frame(vec![wheel(-1.0, Modifiers::NONE)]);
        assert_eq!(h.shell.term().grid().display_offset(), 0);
        assert!(h.state.bottom);
        assert!(h.shell.demo_input().is_empty());
        // Umschalt+Bild auf blättert seitenweise, eine Taste springt ans Ende
        h.click(inside);
        h.frame_with(vec![Harness::key(Key::PageUp, Modifiers::SHIFT)], Modifiers::SHIFT);
        let rows = h.shell.term().screen_lines();
        assert_eq!(h.shell.term().grid().display_offset(), rows);
        assert!(h.shell.demo_input().is_empty());
        h.frame(vec![Event::Text("x".into())]);
        assert_eq!(h.shell.term().grid().display_offset(), 0);
        assert_eq!(h.shell.demo_input(), b"x".to_vec());
    }

    #[test]
    fn new_output_follows_only_at_bottom() {
        let mut h = Harness::new(&lines(200));
        h.shell.feed_demo(&lines(5));
        h.frame(vec![]);
        assert!(h.state.bottom);
        assert_eq!(h.shell.term().grid().display_offset(), 0);
        h.frame(vec![Event::PointerMoved(h.at(3.0, 3)), wheel(2.0, Modifiers::NONE)]);
        h.shell.feed_demo(&lines(5));
        h.frame(vec![]);
        // Zurückgescrollt bleibt die Ansicht stehen
        assert_eq!(h.shell.term().grid().display_offset(), 11);
    }

    #[test]
    fn wheel_in_mouse_mode_and_alternate_screen() {
        let mut h = Harness::new(b"\x1b[?1000h\x1b[?1006h");
        h.frame(vec![Event::PointerMoved(h.at(2.5, 3)), wheel(1.0, Modifiers::NONE)]);
        assert_eq!(h.shell.demo_input(), b"\x1b[<64;3;4M", "je Raste ein Ereignis");
        let mut h = Harness::new(b"\x1b[?1049h");
        h.frame(vec![Event::PointerMoved(h.at(2.5, 3)), wheel(-1.0, Modifiers::NONE)]);
        assert_eq!(h.shell.demo_input(), b"\x1b[B".repeat(3));
    }
}
