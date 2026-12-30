//! Eingebauter Editor im Dateitransfer. Er gehört dem Tab (`TransferTab::editors`), nicht den Dialogen:
//! die schließt eine Sperre, ungespeicherter Text wäre dann weg. Speichern erledigt der Tab
//! (`TransferTab::save_editor`), bei einer Datei vom Server lädt er sie gleich wieder hoch.

use super::text::{self, Doc, Enc, Eol, Index};
use super::TransferTab;
use crate::app::App;
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::theme::Palette;
use crate::ui_util;
use egui::text::{CCursor, CCursorRange};
use egui::{pos2, vec2, Align, FontId, Id, Key, Layout, Modifiers, Rect, RichText, Sense, Ui, UiBuilder};
use std::path::PathBuf;
use std::time::SystemTime;

const FONT: f32 = 13.0;

#[derive(Clone, PartialEq, Debug)]
pub enum Target {
    /// Datei auf diesem PC und ihr Stand beim Laden
    Local { path: PathBuf, stamp: Option<(SystemTime, u64)> },
    /// Datei auf dem Server, `edit`: Kennung in `TransferTab::edits`
    Remote { path: String, edit: u64 },
}

/// Ansicht großer Dateien: nur die sichtbaren Zeilen, gewählt werden ganze Zeilen.
struct Big {
    index: Index,
    anchor: usize,
    active: usize,
    /// Treffer der Suche; weg, sobald eine Zeile angeklickt wird
    hit: Option<(usize, usize)>,
    scroll: Option<usize>,
}

pub struct Editor {
    pub id: u64,
    pub target: Target,
    pub title: String,
    pub text: String,
    saved: String,
    pub enc: Enc,
    pub eol: Eol,
    saved_as: (Enc, Eol),
    wrap: bool,
    bar: bool,
    needle: String,
    with: String,
    case: bool,
    line: String,
    /// Auswahl als Zeichenbereich. Das Textfeld vergisst seine, sobald es den Fokus abgibt, Suchleiste
    /// und Menü brauchen sie aber
    chosen: (usize, usize),
    cursor: usize,
    /// Auswahl für das nächste Bild (Suche, Gehe zu)
    select: Option<(usize, usize)>,
    /// Meldung unten, `true`: Fehler
    pub note: Option<(bool, String)>,
    big: Option<Big>,
    ask_close: bool,
    /// Nach dem Speichern schließen
    pub closing: bool,
    focus: bool,
    focus_find: bool,
    raise: bool,
    /// Das wievielte offene Fenster: leicht versetzt
    place: usize,
}

/// Was der Tab nach einem Bild tun soll
#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct Out {
    pub save: bool,
    pub close: bool,
}

impl Editor {
    pub fn new(id: u64, target: Target, title: String, doc: Doc, place: usize) -> Editor {
        let note = doc.mixed.then(|| (false, t("Die Zeilenenden sind gemischt, beim Speichern werden sie einheitlich.", "Mixed line endings, saving makes them uniform.").to_string()));
        let big = (doc.text.len() > text::BIG_BYTES).then(|| Big { index: Index::new(&doc.text), anchor: 0, active: 0, hit: None, scroll: None });
        Editor {
            id,
            target,
            title,
            saved: doc.text.clone(),
            text: doc.text,
            enc: doc.enc,
            eol: doc.eol,
            saved_as: (doc.enc, doc.eol),
            wrap: false,
            bar: false,
            needle: String::new(),
            with: String::new(),
            case: false,
            line: String::new(),
            chosen: (0, 0),
            cursor: 0,
            select: Some((0, 0)),
            note,
            big,
            ask_close: false,
            closing: false,
            focus: true,
            focus_find: false,
            raise: true,
            place,
        }
    }

    /// Foto: Suchleiste mit Treffer und geändertem Text
    pub fn demo_find(&mut self, needle: &str) {
        self.text += "# geprüft\n";
        (self.bar, self.needle) = (true, needle.into());
        self.select = text::find(&self.text, needle, 0, true, false);
    }

    pub fn edit(&self) -> Option<u64> {
        if let Target::Remote { edit, .. } = self.target { Some(edit) } else { None }
    }

    pub fn modified(&self) -> bool {
        self.text != self.saved || (self.enc, self.eol) != self.saved_as
    }

    pub fn mark_saved(&mut self) {
        self.saved.clone_from(&self.text);
        self.saved_as = (self.enc, self.eol);
        self.note = None;
    }

    /// Die Datei ist schon offen: nach vorn holen.
    pub fn bring_up(&mut self) {
        (self.raise, self.focus) = (true, true);
    }

    fn window_id(&self) -> Id {
        Id::unique(("transfer_editor", self.id))
    }

    fn text_id(&self) -> Id {
        self.window_id().with("text")
    }

    pub fn selection(&self) -> (usize, usize) {
        match &self.big {
            Some(b) => b.hit.unwrap_or_else(|| b.index.range(b.anchor.min(b.active), b.anchor.max(b.active))),
            None => self.chosen,
        }
    }

    /// Auswahl ersetzen, der Cursor steht danach dahinter
    fn put(&mut self, with: &str) {
        let (a, b) = self.selection();
        let rest: String = self.text.chars().skip(b).collect();
        self.text = self.part((0, a)) + with + &rest;
        let end = a + with.chars().count();
        self.select = Some((end, end));
    }

    fn part(&self, (a, b): (usize, usize)) -> String {
        self.text.chars().skip(a).take(b - a).collect()
    }

    /// Nächster oder voriger Treffer, am Ende vorn weiter und umgekehrt.
    fn search(&mut self, forward: bool) {
        if self.needle.is_empty() {
            return;
        }
        let (a, b) = self.selection();
        let hit = |from| text::find(&self.text, &self.needle, from, forward, self.case);
        let first = hit(if forward { b } else { a });
        let again = first.is_none().then(|| hit(if forward { 0 } else { usize::MAX })).flatten();
        self.note = match (first, again) {
            (Some(_), _) => None,
            (None, Some(_)) if forward => Some((false, t("Vom Anfang weitergesucht.", "Continued from the top.").into())),
            (None, Some(_)) => Some((false, t("Vom Ende weitergesucht.", "Continued from the end.").into())),
            (None, None) => Some((true, tf("\"{}\" kommt nicht vor.", "\"{}\" was not found.", &[&self.needle]))),
        };
        self.select = first.or(again).or(self.select);
    }

    /// Gewählten Treffer ersetzen und zum nächsten gehen.
    fn replace_one(&mut self) {
        let (a, b) = self.selection();
        let chosen = self.part((a, b));
        if b > a && text::find(&chosen, &self.needle, 0, true, self.case) == Some((0, b - a)) {
            let with = self.with.clone();
            self.put(&with);
            let end = a + self.with.chars().count();
            match text::find(&self.text, &self.needle, end, true, self.case).or_else(|| text::find(&self.text, &self.needle, 0, true, self.case)) {
                Some(hit) => (self.select, self.note) = (Some(hit), None),
                None => (self.select, self.note) = (Some((end, end)), Some((false, t("Das war der letzte Treffer.", "That was the last match.").into()))),
            }
        } else {
            self.search(true);
        }
    }

    fn replace_every(&mut self) {
        let (text, n) = text::replace_all(&self.text, &self.needle, &self.with, self.case);
        self.text = text;
        self.note = Some((n == 0, if n == 1 { t("Ein Treffer ersetzt.", "One match replaced.").into() } else { tf("{} Treffer ersetzt.", "{} matches replaced.", &[&n.to_string()]) }));
    }

    fn open_bar(&mut self) {
        let chosen = self.part(self.selection());
        if !chosen.is_empty() && !chosen.contains('\n') && self.big.as_ref().is_none_or(|b| b.hit.is_some()) {
            self.needle = chosen;
        }
        (self.bar, self.focus_find) = (true, true);
    }

    fn close_wanted(&mut self) -> bool {
        self.ask_close = self.modified();
        !self.ask_close
    }

    /// Fenster zeichnen. `sending`: Stand des Hochladens vom Tab. `active`: Tasten gehören diesem Editor,
    /// `behind`: ein Dialog liegt darüber.
    fn show(&mut self, ctx: &egui::Context, pal: &Palette, sending: Option<(bool, String)>, active: bool, behind: bool) -> Out {
        let mut out = Out::default();
        let screen = ctx.content_rect();
        let size = vec2(960.0, 680.0).min(screen.size() - vec2(40.0, 60.0)).max(vec2(360.0, 240.0));
        let at = screen.center() - size / 2.0 + vec2(24.0, 24.0) * (self.place % 6) as f32;
        let win = egui::Window::new("").id(self.window_id()).resizable(true).default_size(size).default_pos(at).min_size(vec2(420.0, 240.0)).order(if behind { egui::Order::Background } else { egui::Order::Middle });
        let title = format!("{}{}", if self.modified() { "* " } else { "" }, self.title);
        let mut open = true;
        ui_util::titled(ctx, win, Glyph::Edit, &title, Some(&mut open), |ui| {
            if active && !self.ask_close {
                self.keys(ui, &mut out);
            }
            ui.add_enabled_ui(!self.ask_close, |ui| {
                self.tools(ui, pal, &mut out);
                let h = (ui.available_height() - 26.0).max(80.0);
                let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
                ui.painter().rect(area, 0.0, pal.input_bg, egui::Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);
                let mut child = ui.new_child(UiBuilder::new().max_rect(area.shrink(1.0)).layout(Layout::top_down(Align::Min)));
                child.shrink_clip_rect(area.shrink(1.0));
                if self.big.is_some() {
                    self.big_ui(&mut child, pal);
                } else {
                    self.text_ui(&mut child, pal, area.shrink(1.0));
                }
                self.status(ui, pal, sending);
            });
        });
        if !behind && std::mem::take(&mut self.raise) {
            ctx.move_to_top(egui::LayerId::new(egui::Order::Middle, self.window_id()));
        }
        if !open && !self.ask_close {
            out.close = self.close_wanted();
        }
        if self.ask_close && !behind {
            self.ask(ctx, &mut out);
        }
        out
    }

    fn bar_ids(&self) -> [Id; 3] {
        ["find", "with", "line"].map(|n| self.window_id().with(n))
    }

    fn keys(&mut self, ui: &mut Ui, out: &mut Out) {
        let ctx = ui.ctx().clone();
        let hit = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        if hit(Modifiers::CTRL, Key::S) {
            out.save = true;
        }
        if hit(Modifiers::CTRL, Key::F) || hit(Modifiers::CTRL, Key::H) {
            self.open_bar();
        }
        if hit(Modifiers::CTRL, Key::G) {
            self.open_bar();
            self.focus_find = false;
            ctx.memory_mut(|m| m.request_focus(self.bar_ids()[2]));
        }
        if hit(Modifiers::SHIFT, Key::F3) {
            self.search(false);
        } else if hit(Modifiers::NONE, Key::F3) {
            self.search(true);
        }
    }

    fn tools(&mut self, ui: &mut Ui, pal: &Palette, out: &mut Out) {
        ui.horizontal(|ui| {
            let save = if self.edit().is_some() { t("Speichern und hochladen", "Save and upload") } else { t("Speichern", "Save") };
            out.save |= ui_util::icon_button(ui, Glyph::Save, save, true).on_hover_text(t("Strg+S", "Ctrl+S")).clicked();
            if ui_util::icon_button(ui, Glyph::Search, t("Suchen und ersetzen", "Find and replace"), true).on_hover_text(t("Strg+F", "Ctrl+F")).clicked() {
                if self.bar {
                    self.bar = false;
                } else {
                    self.open_bar();
                }
            }
            if self.big.is_none() {
                ui.checkbox(&mut self.wrap, t("Zeilenumbruch", "Word wrap"));
            } else {
                ui.label(RichText::new(t("Große Datei, nur zum Ansehen.", "Large file, view only.")).color(pal.text_weak));
                if ui_util::icon_button(ui, Glyph::Edit, t("Trotzdem bearbeiten", "Edit anyway"), true).on_hover_text(t("Bei sehr großen Dateien wird die Eingabe träge.", "Typing gets slow in very large files.")).clicked() {
                    let (a, _) = self.selection();
                    (self.big, self.select, self.focus) = (None, Some((a, a)), true);
                }
            }
        });
        if !self.bar {
            return;
        }
        let ctx = ui.ctx().clone();
        let [find, with, line] = self.bar_ids();
        let enter = |r: &egui::Response| r.lost_focus() && ctx.input(|i| i.key_pressed(Key::Enter));
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut self.needle).id(find).desired_width(230.0).hint_text(t("Suchen", "Find")));
            if std::mem::take(&mut self.focus_find) {
                r.request_focus();
            }
            let on = !self.needle.is_empty();
            if enter(&r) {
                self.search(!ctx.input(|i| i.modifiers.shift));
                r.request_focus();
            }
            if ui.add_enabled(on, egui::Button::new(t("Zurück", "Previous"))).on_hover_text(t("Umschalt+F3", "Shift+F3")).clicked() {
                self.search(false);
            }
            if ui.add_enabled(on, egui::Button::new(t("Weiter", "Next"))).on_hover_text("F3").clicked() {
                self.search(true);
            }
            ui.checkbox(&mut self.case, t("Groß/klein beachten", "Match case"));
            ui.add_space(12.0);
            let r = ui.add(egui::TextEdit::singleline(&mut self.line).id(line).desired_width(64.0).hint_text(t("Zeile", "Line")));
            let go = enter(&r) | ui.button(t("Gehe zu", "Go to")).on_hover_text(t("Strg+G", "Ctrl+G")).clicked();
            if let (true, Ok(n)) = (go, self.line.trim().parse::<usize>()) {
                let at = text::line_start(&self.text, n);
                (self.select, self.focus) = (Some((at, at)), true);
            }
        });
        if self.big.is_none() {
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut self.with).id(with).desired_width(230.0).hint_text(t("Ersetzen durch", "Replace with")));
                let on = !self.needle.is_empty();
                if ui.add_enabled(on, egui::Button::new(t("Ersetzen", "Replace"))).clicked() || enter(&r) {
                    self.replace_one();
                }
                if ui.add_enabled(on, egui::Button::new(t("Alle ersetzen", "Replace all"))).clicked() {
                    self.replace_every();
                }
            });
        }
    }

    fn text_ui(&mut self, ui: &mut Ui, pal: &Palette, area: Rect) {
        let id = self.text_id();
        // Zurück im Text gilt wieder, was gewählt war
        if self.focus {
            self.select = self.select.or(Some(self.chosen));
        }
        let sa = if self.wrap { egui::ScrollArea::vertical() } else { egui::ScrollArea::both() };
        sa.id_salt("text_scroll").auto_shrink([false, false]).show(ui, |ui| {
            let w = if self.wrap { ui.available_width() } else { f32::INFINITY };
            let edit = egui::TextEdit::multiline(&mut self.text).id(id).font(FontId::monospace(FONT)).frame(egui::Frame::NONE.inner_margin(4)).desired_width(w).clip_text(false).lock_focus(true).text_color(pal.text);
            let out = edit.min_size(area.size() - vec2(4.0, 4.0)).show(ui);
            if let Some(r) = out.cursor_range {
                self.cursor = r.primary.index.0;
                self.chosen = (r.primary.index.0.min(r.secondary.index.0), r.primary.index.0.max(r.secondary.index.0));
            }
            let at = |c| out.galley.pos_from_cursor(CCursor::new(c)).translate(out.galley_pos.to_vec2());
            if let Some((a, b)) = self.select.take() {
                let mut st = out.state.clone();
                st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
                st.store(ui.ctx(), id);
                (self.cursor, self.chosen) = (b, (a, b));
                if a > 0 && !ui.clip_rect().contains_rect(at(b)) {
                    ui.scroll_to_rect(at(a), Some(Align::Center));
                }
                ui.ctx().request_repaint();
            }
            if std::mem::take(&mut self.focus) {
                out.response.request_focus();
            }
            // Ohne Fokus zeichnet das Textfeld keine Auswahl, den Treffer der Suche muss man aber sehen
            let (from, to) = (at(self.chosen.0), at(self.chosen.1));
            if !out.response.has_focus() && self.chosen.1 > self.chosen.0 && from.top() == to.top() {
                ui.painter().rect_filled(Rect::from_min_max(from.min, to.max), 0.0, pal.select.gamma_multiply(0.35));
            }
            out.response.context_menu(|ui| self.menu(ui, true));
        });
    }

    fn menu(&mut self, ui: &mut Ui, writable: bool) {
        use crate::mainui::{mi, mi_enabled};
        let ctx = ui.ctx().clone();
        ui.set_min_width(190.0);
        let (a, b) = self.selection();
        if writable && mi_enabled(ui, Glyph::Delete, t("Ausschneiden", "Cut"), b > a) {
            ctx.copy_text(self.part((a, b)));
            self.put("");
            self.focus = true;
        }
        if mi_enabled(ui, Glyph::Copy, t("Kopieren", "Copy"), b > a) {
            ctx.copy_text(self.part((a, b)));
        }
        if writable && mi(ui, Glyph::Open, t("Einfügen", "Paste")) {
            if let Some(s) = crate::mainui::clipboard_text() {
                self.put(&s.replace("\r\n", "\n"));
            }
            self.focus = true;
        }
        if mi(ui, Glyph::Check, t("Alles markieren", "Select all")) {
            self.select = Some((0, self.text.chars().count()));
            self.focus = true;
        }
    }

    fn big_ui(&mut self, ui: &mut Ui, pal: &Palette) {
        let id = self.text_id();
        let font = FontId::monospace(FONT);
        let row = ui.fonts_mut(|f| f.row_height(&font)) + 2.0;
        let area = ui.max_rect();
        let Some(big) = &mut self.big else { return };
        if let Some((a, b)) = self.select.take() {
            (big.anchor, big.active) = (big.index.line_of(a), big.index.line_of(b.saturating_sub(1).max(a)));
            big.hit = (b > a).then_some((a, b));
            big.scroll = Some(big.anchor);
            self.cursor = a;
        }
        let bg = ui.interact(area, id, Sense::click());
        if std::mem::take(&mut self.focus) || bg.clicked() {
            bg.request_focus();
        }
        let mut sa = egui::ScrollArea::both().id_salt("big_scroll").auto_shrink([false, false]);
        if let Some(l) = big.scroll.take() {
            sa = sa.vertical_scroll_offset((l as f32 * row - area.height() / 3.0).max(0.0));
        }
        let mut clicked = None;
        sa.show_rows(ui, row, big.index.lines(), |ui, range| {
            let (lo, hi) = (big.anchor.min(big.active), big.anchor.max(big.active));
            for i in range {
                let galley = ui.painter().layout_no_wrap(big.index.line(&self.text, i).to_string(), font.clone(), pal.text);
                let w = (galley.size().x + 10.0).max(ui.available_width());
                let (r, resp) = ui.allocate_exact_size(vec2(w, row), Sense::click());
                if (lo..=hi).contains(&i) {
                    ui.painter().rect_filled(r, 0.0, pal.select_weak);
                }
                if let Some((a, b)) = big.hit.filter(|_| i == lo) {
                    let from = big.index.range(i, i).0;
                    let x = |c: usize| galley.pos_from_cursor(CCursor::new(c - from)).left() + r.left() + 5.0;
                    ui.painter().rect_filled(Rect::from_min_max(pos2(x(a), r.top()), pos2(x(b), r.bottom())), 0.0, pal.select);
                }
                ui.painter().galley(r.min + vec2(5.0, 1.0), galley, pal.text);
                if resp.clicked() || resp.secondary_clicked() && !(lo..=hi).contains(&i) {
                    clicked = Some((i, ui.input(|x| x.modifiers.shift)));
                }
            }
        });
        if let Some((i, shift)) = clicked {
            if !shift {
                big.anchor = i;
            }
            (big.active, big.hit) = (i, None);
            self.cursor = big.index.range(i, i).0;
            ui.memory_mut(|m| m.request_focus(id));
        }
        if ui.memory(|m| m.has_focus(id)) {
            if ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::A)) {
                (big.anchor, big.active, big.hit) = (0, big.index.lines() - 1, None);
            }
            if ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
                ui.ctx().copy_text(self.part(self.selection()));
            }
        }
    }

    fn status(&mut self, ui: &mut Ui, pal: &Palette, sending: Option<(bool, String)>) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let small = |s: String| RichText::new(s).size(12.0);
            let (line, col) = match &self.big {
                Some(b) => (b.active + 1, 1),
                None => text::line_col(&self.text, self.cursor),
            };
            ui.label(small(tf("Zeile {}, Spalte {}", "Line {}, column {}", &[&line.to_string(), &col.to_string()])));
            ui.menu_button(small(self.enc.name().into()), |ui| {
                for e in Enc::ALL {
                    if ui.radio(self.enc == e, e.name()).clicked() {
                        self.enc = e;
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text(t("Kodierung beim Speichern", "Encoding when saving"));
            let eol = |e| if e == Eol::Lf { "LF (Linux)" } else { "CRLF (Windows)" };
            ui.menu_button(small(eol(self.eol).into()), |ui| {
                for e in [Eol::Lf, Eol::Crlf] {
                    if ui.radio(self.eol == e, eol(e)).clicked() {
                        self.eol = e;
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text(t("Zeilenenden beim Speichern", "Line endings when saving"));
            let note = self.note.clone().or(sending).or_else(|| self.modified().then(|| (false, t("Geändert", "Modified").to_string())));
            if let Some((bad, s)) = note {
                ui.add(egui::Label::new(small(s).color(if bad { pal.danger } else { pal.text })).truncate());
            }
        });
    }

    fn ask(&mut self, ctx: &egui::Context, out: &mut Out) {
        let title = t("Änderungen speichern?", "Save changes?");
        let win = egui::Window::new("").id(self.window_id().with("ask")).order(egui::Order::Foreground).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(380.0).max_width(460.0);
        let mut open = true;
        let mut pick = None;
        ui_util::titled(ctx, win, Glyph::Edit, title, Some(&mut open), |ui| {
            ui.add(egui::Label::new(tf("{} wurde geändert.", "{} has been changed.", &[&self.title])).wrap());
            ui.add_space(8.0);
            ui_util::footer_row(ui, |ui| {
                let r = ui_util::button_group(ui, &[(&Glyph::Save, t("Speichern", "Save"), true), (&Glyph::Delete, t("Verwerfen", "Discard"), true), (&Glyph::Cancel, t("Abbrechen", "Cancel"), true)]);
                pick = r.iter().position(|r| r.clicked());
            });
        });
        match pick {
            Some(0) => (out.save, self.closing) = (true, true),
            Some(1) => out.close = true,
            _ => {}
        }
        if pick.is_some() || !open {
            self.ask_close = false;
        }
    }
}

/// Offene Editoren des Dateitransfers im aktiven Tab, einmal je Bild vor den Dialogen. Gesperrt bleiben
/// sie unsichtbar stehen.
pub fn show_open(app: &mut App, ctx: &egui::Context) {
    if app.locked {
        return;
    }
    let (pal, behind) = (app.pal, !app.dialogs.is_empty());
    let Some(x) = app.active_session().and_then(|id| app.sessions.transfer_mut(id)) else { return };
    if x.editors.is_empty() {
        x.editor_active = None;
        return;
    }
    // Tasten gehören dem zuletzt angeklickten Editor, bis ins Hauptfenster geklickt wird
    if let Some(p) = ctx.input(|i| i.pointer.press_origin().filter(|_| i.pointer.any_pressed())).filter(|_| !behind) {
        match ctx.layer_id_at(p) {
            Some(l) if l.order != egui::Order::Background => {
                if let Some(ed) = x.editors.iter().find(|e| e.window_id() == l.id) {
                    x.editor_active = Some(ed.id);
                }
            }
            _ => x.editor_active = None,
        }
    }
    if let Some(ed) = x.editors.iter().find(|e| e.raise) {
        x.editor_active = Some(ed.id);
    }
    // Esc schließt nur die Suchleiste und die Rückfrage, nie den Editor
    if !behind && !egui::Popup::is_any_open(ctx) && !x.editors.iter().any(|e| e.ask_close) && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        if let Some(ed) = x.editors.iter_mut().find(|e| Some(e.id) == x.editor_active) {
            (ed.bar, ed.focus) = (false, true);
        }
    }
    for i in (0..x.editors.len()).rev() {
        let sending = x.editors[i].edit().and_then(|e| x.sending(e));
        let active = !behind && x.editor_active == Some(x.editors[i].id);
        let mut out = x.editors[i].show(ctx, &pal, sending, active, behind);
        if !out.save && !out.close {
            continue;
        }
        let mut ed = x.editors.remove(i);
        if out.save {
            let saved = x.save_editor(&mut ed);
            out.close |= std::mem::take(&mut ed.closing) && saved;
        }
        if out.close {
            x.editor_closed(&ed);
        } else {
            x.editors.insert(i, ed);
        }
        ctx.request_repaint();
    }
}

impl TransferTab {
    /// Hat ein offener Editor die Tasten?
    pub fn editor_has_keys(&self) -> bool {
        self.editor_active.is_some()
    }
}
