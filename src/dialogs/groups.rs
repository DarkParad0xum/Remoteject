//! Fenster für Gruppeneinträge: links die Verbindungsarten mit ihren Gruppen als Baum, rechts die Felder der
//! gewählten Gruppe, sofort bearbeitbar. Gruppeneinstellungen und Gruppenanmeldedaten sind dasselbe Fenster,
//! was sie unterscheidet, steht in `Entry`.

use crate::app::{natural_cmp, App, DialogView};
use crate::dialogs::options::field;
use crate::i18n::{t, tf, tk};
use crate::icons::{self, Glyph};
use crate::model::*;
use crate::saving::{self, Saving};
use crate::ui_util;
use egui::{pos2, vec2, Rect, RichText, Sense, Ui};
use frameject::settings::{self as frame, TreeRow};
use serde::{de::DeserializeOwned, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

/// Ein Gruppeneintrag, den das Fenster zeigt und speichert.
pub(crate) trait Entry: Clone + Serialize + DeserializeOwned + 'static {
    /// Kennung des Fensters
    const WINDOW: &'static str;
    /// Gemerkte Größe des Fensters je PC
    const SIZE_KEY: &'static str;
    /// Breite des Baums, wenn gezogen
    const TREE_KEY: &'static str;
    const GLYPH: Glyph;
    /// Geben zwei PCs verschiedene Felder an, gilt der Inhalt als Ganzes (`merge::typed`)
    const WHOLE: bool;

    fn title() -> &'static str;
    /// Überschrift über den Feldern
    fn section() -> &'static str;
    /// Leerer Gruppeneintrag ohne Namen
    fn fresh(proto: Protocol) -> Self;
    fn all(app: &App) -> &[Self];
    fn id(&self) -> &str;
    fn id_mut(&mut self) -> &mut String;
    fn name(&self) -> &str;
    fn name_mut(&mut self) -> &mut String;
    fn scope(&self) -> &str;
    fn scope_mut(&mut self) -> &mut String;
    fn proto(&self) -> Protocol;
    fn is_group(&self) -> bool;
    fn in_folder(f: &Folder, id: &str) -> bool;
    fn in_conn(c: &Connection, id: &str) -> bool;
    fn store(self, app: &mut App);
    fn remove(app: &mut App, id: &str);
    fn fields(&mut self, ui: &mut Ui, app: &App, on: bool, place: &str);
    fn name_taken() -> &'static str;
    /// Überschrift und Frage vor dem Löschen, `{}` ist der Name
    fn ask_delete() -> (&'static str, &'static str);
    /// Text und Quelle für das Logbuch
    fn saved_log() -> (&'static str, &'static str);

    fn find<'a>(app: &'a App, id: &str) -> Option<&'a Self> {
        Self::all(app).iter().find(|e| same_id(e.id(), id))
    }
}

/// Wohin es geht, sobald ungespeicherte Änderungen geklärt sind.
#[derive(Clone)]
enum Next {
    /// Art und Gruppe im Baum, ohne Gruppe nur die Art
    Show(Protocol, Option<String>),
    New,
    Copy,
    Close,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Answer {
    Save,
    Discard,
    Back,
}

enum Act {
    Go(Next),
    Delete,
    /// Speichern und schließen
    Ok,
    Apply,
    Cancel,
}

pub(crate) struct Groups<T: Entry> {
    proto: Protocol,
    /// Was rechts steht; `None`: im Baum ist eine Art gewählt
    pub(crate) draft: Option<T>,
    /// Stand beim Auswählen, zum Zusammenführen mit einem anderen PC
    base: Option<T>,
    /// `draft` nach dem ersten Bild: was ein Feld beim Anzeigen zurechtrückt, ist keine Änderung
    seen: Option<T>,
    is_new: bool,
    /// Bereich, mit dem neue Einträge beginnen
    default_scope: String,
    closed: HashSet<Protocol>,
    search: String,
    focus_name: bool,
    /// Offene Rückfrage zu ungespeicherten Änderungen
    ask: Option<(Next, Rc<Cell<Option<Answer>>>)>,
    /// Nach dem Speichern
    then: Option<Next>,
    /// Hier gelöscht: verschwindet er, geht auch, was noch in den Feldern steht
    deleted: Rc<RefCell<Option<String>>>,
    saving: Saving<()>,
}

const SIZE: egui::Vec2 = vec2(940.0, 640.0);
const MIN_SIZE: egui::Vec2 = vec2(720.0, 400.0);
const TREE_W: f32 = 236.0;

impl<T: Entry> Groups<T> {
    /// Neue Einträge beginnen im Bereich des Ordners `folder`, wenn das Konto dort ändern darf.
    pub(crate) fn new_in(app: &App, folder: &str) -> Self {
        Groups {
            proto: Protocol::Rdp,
            draft: None,
            base: None,
            seen: None,
            is_new: false,
            default_scope: app.default_scope(folder),
            closed: HashSet::new(),
            search: String::new(),
            focus_name: false,
            ask: None,
            then: None,
            deleted: Rc::default(),
            saving: Saving::default(),
        }
    }

    /// Gruppe wählen, unbekannt oder `None`: nur die Art.
    pub(crate) fn select(&mut self, app: &App, proto: Protocol, id: Option<&str>) {
        let found = id.and_then(|id| T::find(app, id)).filter(|e| e.is_group()).cloned();
        self.proto = found.as_ref().map_or(proto, |e| e.proto());
        self.base = found.clone();
        self.draft = found;
        self.seen = None;
        self.is_new = false;
    }

    /// "Neu": leerer Eintrag der gewählten Art im Bereich ab Werk des Fensters.
    pub(crate) fn start_new(&mut self) {
        let mut e = T::fresh(self.proto);
        *e.scope_mut() = self.default_scope.clone();
        self.begin(e.clone(), e);
    }

    /// "Kopieren": wie der gewählte Eintrag, mit eigenem Namen.
    fn start_copy(&mut self, app: &App) {
        let Some(old) = self.draft.clone() else { return };
        let mut e = old.clone();
        *e.id_mut() = new_id();
        let base = tf("{} - Kopie", "{} - Copy", &[&old.name()]);
        let taken = |n: &str| T::all(app).iter().any(|x| same_place(x, &old) && x.name().eq_ignore_ascii_case(n));
        *e.name_mut() = std::iter::once(base.clone()).chain((2..).map(|i| format!("{base} {i}"))).find(|n| !taken(n)).unwrap_or(base);
        // Gegen einen leeren Eintrag verglichen gilt die Kopie gleich als ungespeichert
        let mut empty = T::fresh(self.proto);
        *empty.id_mut() = e.id().to_string();
        self.begin(e, empty);
    }

    fn begin(&mut self, draft: T, base: T) {
        self.closed.remove(&self.proto);
        self.search.clear();
        (self.draft, self.base, self.seen) = (Some(draft), Some(base.clone()), Some(base));
        self.is_new = true;
        self.focus_name = true;
    }

    /// Steht rechts etwas, das noch nicht gespeichert ist?
    pub(crate) fn dirty(&self) -> bool {
        match (&self.draft, &self.seen) {
            (Some(d), Some(s)) => !same(d, s),
            _ => false,
        }
    }

    /// Ohne eigene Änderungen folgt die Anzeige der Datenbank, auch wenn ein anderer PC speichert.
    fn follow(&mut self, app: &App) {
        let Some(id) = self.draft.as_ref().filter(|_| !self.is_new).map(|d| d.id().to_string()) else { return };
        let now = T::find(app, &id);
        let here = self.deleted.borrow().as_deref().is_some_and(|d| same_id(d, &id));
        let stale = match (now, &self.base) {
            (Some(n), Some(b)) => !same(n, b),
            _ => true,
        };
        if stale && (!self.dirty() || (now.is_none() && here)) {
            self.select(app, self.proto, Some(&id));
        }
    }

    /// Speichern ohne Oberfläche, wartend.
    #[cfg(test)]
    pub(crate) fn save(&mut self, app: &mut App) -> Result<(), String> {
        app.grouped(|app| self.save_in(app))?;
        self.saved(app);
        Ok(())
    }

    /// Nach der Bestätigung.
    fn saved(&mut self, app: &mut App) {
        let Some(d) = &self.draft else { return };
        let (id, (text, source)) = (d.id().to_string(), T::saved_log());
        app.log("Info", &format!("{text} -> {}", d.name().trim()), source);
        self.select(app, self.proto, Some(&id));
    }

    /// Name nötig und je Art und Bereich eindeutig, Bereich geprüft (`check_scope`).
    fn save_in(&mut self, app: &mut App) -> Result<(), crate::fault::Fault> {
        let Some(mut mine) = self.draft.clone() else { return Ok(()) };
        let name = mine.name().trim().to_string();
        if name.is_empty() {
            return Err(no_name().into());
        }
        *mine.name_mut() = name;
        let (id, scope) = (mine.id().to_string(), mine.scope().to_string());
        if T::all(app).iter().any(|e| same_place(e, &mine) && e.name().eq_ignore_ascii_case(mine.name()) && !same_id(e.id(), &id)) {
            return Err(T::name_taken().into());
        }
        let (folders, conns) = users::<T>(app, &id);
        let uses: Vec<String> = folders.iter().map(|f| f.id.clone()).chain(conns.iter().map(|c| c.parent.clone())).collect();
        let theirs = if self.is_new { None } else { Some(T::find(app, &id).cloned().ok_or_else(crate::dbfile::merge::gone_text)?) };
        check_scope(app, theirs.as_ref().map(|e| e.scope()), &scope, &uses)?;
        if let Some(theirs) = theirs {
            mine = crate::dbfile::merge::typed(self.base.get_or_insert_with(|| theirs.clone()), &mine, &theirs, T::WHOLE)?;
            *mine.scope_mut() = scope;
        }
        mine.store(app);
        Ok(())
    }

    fn begin_save(&mut self, app: &mut App, then: Option<Next>) {
        let name = self.draft.as_ref().map(|d| d.name().trim().to_string()).unwrap_or_default();
        if name.is_empty() {
            self.focus_name = true;
            return app.error(T::title(), no_name());
        }
        self.then = then;
        app.begin_saving(&mut self.saving, &name);
    }

    /// Weiter ohne Rückfrage. `false`: das Fenster schließt.
    fn go(&mut self, app: &App, next: Next) -> bool {
        match next {
            Next::Show(proto, id) => self.select(app, proto, id.as_deref()),
            Next::New => self.start_new(),
            Next::Copy => self.start_copy(app),
            Next::Close => return false,
        }
        true
    }

    /// Weiter, vorher nach ungespeicherten Änderungen fragen.
    fn go_or_ask(&mut self, app: &mut App, next: Next) -> bool {
        if let Next::Show(_, Some(id)) = &next {
            if self.draft.as_ref().is_some_and(|d| same_id(d.id(), id)) {
                return true;
            }
        }
        if !self.dirty() {
            return self.go(app, next);
        }
        let answer = Rc::new(Cell::new(None));
        let text = match self.draft.as_ref().map(|d| d.name().trim()).unwrap_or_default() {
            "" => t("Die neue Gruppe ist noch nicht gespeichert.", "The new group has not been saved yet.").to_string(),
            n => tf("\"{}\" hat ungespeicherte Änderungen.", "\"{}\" has unsaved changes.", &[&n]),
        };
        app.open_dialog(Box::new(AskSave { text, answer: answer.clone() }));
        self.ask = Some((next, answer));
        true
    }

    fn delete(&self, app: &mut App) {
        let Some(d) = &self.draft else { return };
        let (id, name) = (d.id().to_string(), d.name().to_string());
        let (folders, conns) = users::<T>(app, &id);
        let (title, question) = T::ask_delete();
        let mut text = question.replacen("{}", &name, 1);
        let used = folders.len() + conns.len();
        if used > 0 {
            text.push_str("\n\n");
            text.push_str(&tf("Sie werden von {} Einträgen verwendet, diese erben danach wieder.", "They are used by {} entries, which will inherit again afterwards.", &[&used.to_string()]));
        }
        let deleted = self.deleted.clone();
        app.ask(
            title,
            &text,
            Box::new(move |app: &mut App| {
                *deleted.borrow_mut() = Some(id.clone());
                // Die Zuordnungen nimmt der Speicher im selben Vorgang mit
                app.save_later(
                    &name,
                    move |app| {
                        T::remove(app, &id);
                        Ok(())
                    },
                    |app, r| {
                        app.saved_ok(r);
                    },
                );
            }),
        );
    }

    /// Der Baum links. Rückgabe: wohin geklickt wurde.
    fn tree(&mut self, ui: &mut Ui, r: Rect, app: &App) -> Option<Next> {
        let query = self.search.trim().to_lowercase();
        let mut next = None;
        frame::tree(ui, r, |ui| {
            let mut found = false;
            for proto in Protocol::ALL {
                let title = tk(proto.label_key());
                let all = query.is_empty() || title.to_lowercase().contains(&query);
                let mut rows: Vec<(&T, String)> = T::all(app).iter().filter(|e| e.is_group() && e.proto() == proto).map(|e| (e, app.scoped_label(e.name(), e.scope()))).filter(|(_, l)| all || l.to_lowercase().contains(&query)).collect();
                rows.sort_by(|a, b| natural_cmp(&a.1, &b.1));
                let fresh = self.draft.as_ref().filter(|d| self.is_new && d.proto() == proto && query.is_empty());
                if !all && rows.is_empty() {
                    continue;
                }
                found = true;
                let has_rows = !rows.is_empty() || fresh.is_some();
                let open = !query.is_empty() || !self.closed.contains(&proto);
                let glyph = crate::tabs::logbook::proto_glyph(proto);
                let row = TreeRow { title, icon: &glyph, indent: frame::ARROW, selected: self.draft.is_none() && self.proto == proto, open: has_rows.then_some(open) };
                let (resp, toggle) = frame::tree_row(ui, &row);
                if toggle {
                    if !self.closed.remove(&proto) {
                        self.closed.insert(proto);
                    }
                } else if resp.clicked() {
                    next = Some(Next::Show(proto, None));
                }
                if !open {
                    continue;
                }
                for (e, label) in &rows {
                    let selected = !self.is_new && self.draft.as_ref().is_some_and(|d| same_id(d.id(), e.id()));
                    if frame::tree_row(ui, &TreeRow { title: label, icon: &T::GLYPH, indent: 2.0 * frame::ARROW + 4.0, selected, open: None }).0.clicked() {
                        next = Some(Next::Show(proto, Some(e.id().to_string())));
                    }
                }
                if let Some(d) = fresh {
                    let name = if d.name().trim().is_empty() { t("(neu)", "(new)") } else { d.name().trim() };
                    frame::tree_row(ui, &TreeRow { title: name, icon: &T::GLYPH, indent: 2.0 * frame::ARROW + 4.0, selected: true, open: None });
                }
            }
            if !found {
                frame::nothing_found(ui);
            }
        });
        next
    }

    /// Die Seite rechts. `on`: die Felder lassen sich ändern.
    fn page(&mut self, ui: &mut Ui, app: &App, on: bool, scope_on: bool) {
        let focus = std::mem::take(&mut self.focus_name);
        let at = self.default_scope.clone();
        let Some(d) = &mut self.draft else {
            let any = T::all(app).iter().any(|e| e.is_group() && e.proto() == self.proto);
            let text = if any { t("Links eine Gruppe wählen, \"Neu\" legt eine an.", "Pick a group on the left, \"New\" creates one.") } else { t("Hier gibt es noch keine Gruppe, \"Neu\" legt eine an.", "There is no group here yet, \"New\" creates one.") };
            ui.label(RichText::new(text).weak());
            return;
        };
        let id = d.id().to_string();
        // Je Eintrag eigene Kennungen: sonst holte Strg+Z Text aus dem vorigen Eintrag zurück
        ui.push_id(&id, |ui| {
            if !on {
                ui.label(RichText::new(view_only()).weak());
            }
            field(ui, t("Name", "Name"), |ui| {
                let r = ui.add_enabled(on, egui::TextEdit::singleline(d.name_mut()).desired_width(ui.available_width() - 4.0));
                if focus {
                    r.request_focus();
                }
            });
            field(ui, t("Bereich", "Scope"), |ui| scope_combo(ui, app, &at, d.scope_mut(), scope_on));
            frame::section(ui, T::section());
            let place = d.scope().to_string();
            d.fields(ui, app, on, &place);
            if !self.is_new {
                used_by::<T>(ui, app, &id);
            }
        });
    }
}

impl<T: Entry> DialogView for Groups<T> {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        self.follow(app);
        let busy = self.saving.busy();
        let sel = self.draft.as_ref();
        // Ändern nur im Bereich des gespeicherten Eintrags mit Recht dazu; neue in einem Bereich mit Recht
        let can_new = !app.scope_choices(&self.default_scope).is_empty();
        let may = !self.is_new && self.base.as_ref().is_some_and(|b| app.can_edit_in(b.scope()));
        let on = sel.is_some() && (may || (self.is_new && can_new));
        // Bereich wählen: beim Anlegen, ändern nur Administratoren
        let scope_on = on && (self.is_new || app.is_admin());
        // Nur ansehen, wenn sich hier gar nichts ändern lässt (Leser außerhalb des eigenen persönlichen
        // Bereichs, Datenbank nur lesend). Mit Eingaben bleiben die Knöpfe stehen
        let dirty = self.dirty();
        let ro = !app.can_edit() && !can_new && !on && !dirty;
        let title = match sel {
            None => tk(self.proto.label_key()).to_string(),
            Some(d) => format!("{} > {}", tk(d.proto().label_key()), if d.name().trim().is_empty() { t("(neu)", "(new)") } else { d.name().trim() }),
        };
        let mut open = true;
        let mut act = None;
        let win = ui_util::SizedWindow { id: T::WINDOW, key: T::SIZE_KEY, icon: T::GLYPH, title: T::title(), size: SIZE, min: MIN_SIZE };
        win.show(ctx, app, &mut open, |ui, size, app| {
            let (all, _) = ui.allocate_exact_size(size, Sense::hover());
            let line = Rect::from_min_max(pos2(all.left(), all.bottom() - frame::BUTTON_H), all.max);
            let body = Rect::from_min_max(all.min, pos2(all.right(), line.top() - frame::GAP));
            let (left, page) = ui_util::split_kept(ui, app, T::TREE_KEY, body, TREE_W);
            {
                let mut ui = frame::area(ui, body);
                self.saving.lock_fields(&mut ui);
                frame::search_field(&mut frame::area(&mut ui, Rect::from_min_size(left.min, vec2(left.width(), frame::FIELD_H))), &mut self.search);
                let tree = Rect::from_min_max(pos2(left.left(), left.top() + frame::FIELD_H + frame::GAP), left.max);
                act = self.tree(&mut ui, tree, app).map(Act::Go);
                let key = (T::WINDOW, self.draft.as_ref().map(|d| d.id().to_string()));
                frame::page_frame(&mut ui, page, &title, key, |ui| self.page(ui, app, on, scope_on));
            }
            if ro {
                if frame::buttons(ui, line, &[(Glyph::Exit, t("Schließen", "Close"), true)], |_| {})[0].clicked() {
                    act = Some(Act::Cancel);
                }
                return;
            }
            let idle = !busy;
            let mut picked = None;
            let labels = [(Glyph::Save, "OK", idle), (Glyph::Cancel, t("Abbrechen", "Cancel"), !(self.saving.shown() && app.uploading(&self.saving))), (Glyph::Save, if self.saving.shown() { self.saving.label() } else { t("Anwenden", "Apply") }, dirty && idle)];
            let r = frame::buttons(ui, line, &labels, |ui| {
                let not_new = (!can_new).then(|| t("Hier darfst du nichts anlegen.", "You may not create anything here."));
                let rest = if self.draft.is_none() {
                    Some(t("Erst links eine Gruppe wählen.", "Pick a group on the left first."))
                } else if self.is_new {
                    Some(t("Noch nicht gespeichert.", "Not saved yet."))
                } else {
                    (!may).then(view_only)
                };
                for (glyph, label, why, what) in [
                    (Glyph::New, t("Neu", "New"), not_new, Act::Go(Next::New)),
                    (Glyph::Copy, t("Kopieren", "Copy"), rest.or(not_new), Act::Go(Next::Copy)),
                    (Glyph::Delete, t("Löschen", "Delete"), rest, Act::Delete),
                ] {
                    if ui_util::why(ui_util::icon_button_sized(ui, glyph, label, why.is_none() && idle, vec2(84.0, frame::BUTTON_H)), why).clicked() {
                        picked = Some(what);
                    }
                }
                saving::save_note(ui, app, &self.saving);
            });
            let nothing = (!dirty && idle).then(|| t("Nichts geändert.", "Nothing changed."));
            ui_util::why(r[2].clone(), nothing);
            // Strg+S im obersten Dialog wie in den anderen Dialogen
            let top = ui.memory(|m| m.top_modal_layer()).is_none_or(|l| l == ui.layer_id());
            let key = top && ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::S));
            if r[0].clicked() {
                picked = Some(Act::Ok);
            } else if r[1].clicked() {
                picked = Some(Act::Cancel);
            } else if r[2].clicked() || (key && dirty && idle) {
                picked = Some(Act::Apply);
            }
            act = picked.or(act.take());
        });
        if self.seen.is_none() {
            self.seen = self.draft.clone();
        }
        if busy && (!open || matches!(act, Some(Act::Cancel))) {
            // Zurück zum Bearbeiten; lädt es schon hoch oder ist es gerade fertig, bleibt es dabei
            if app.cancel_saving(&mut self.saving) {
                self.then = None;
                return true;
            }
            open = true;
            act = None;
        }
        if !open {
            act = Some(Act::Go(Next::Close));
        }
        let mut keep = true;
        match act {
            None => {}
            Some(Act::Go(_)) if self.ask.is_some() => {}
            Some(Act::Go(next)) => keep = self.go_or_ask(app, next),
            Some(Act::Delete) => self.delete(app),
            Some(Act::Ok) if self.is_new || dirty => self.begin_save(app, Some(Next::Close)),
            Some(Act::Ok | Act::Cancel) => return false,
            Some(Act::Apply) => self.begin_save(app, None),
        }
        match self.ask.as_ref().map(|(_, a)| (a.get(), Rc::strong_count(a))) {
            Some((Some(Answer::Save), _)) => {
                let next = self.ask.take().map(|(n, _)| n);
                self.begin_save(app, next);
            }
            Some((Some(Answer::Discard), _)) => {
                if let Some((next, _)) = self.ask.take() {
                    // Kopiert wird der gespeicherte Stand
                    if !self.is_new {
                        self.draft = self.base.clone();
                    }
                    keep = self.go(app, next);
                }
            }
            Some((Some(Answer::Back), _)) | Some((None, 1)) => self.ask = None,
            _ => {}
        }
        match app.drive_dialog(self, |d| &mut d.saving, Self::save_in) {
            Some(Ok(())) => {
                self.saved(app);
                if let Some(next) = self.then.take() {
                    keep = self.go(app, next);
                }
            }
            Some(Err(e)) => {
                self.then = None;
                app.error(T::title(), &e);
            }
            None => {}
        }
        keep
    }
}

/// Rückfrage, bevor ungespeicherte Änderungen aus den Feldern verschwinden.
pub(crate) struct AskSave {
    pub(crate) text: String,
    pub(crate) answer: Rc<Cell<Option<Answer>>>,
}

impl DialogView for AskSave {
    fn show(&mut self, ctx: &egui::Context, _: &mut App) -> bool {
        let title = t("Änderungen speichern?", "Save changes?");
        let win = egui::Window::new(title).id(egui::Id::unique("groups_ask")).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(380.0).max_width(460.0);
        let mut open = true;
        let mut pick = None;
        ui_util::titled(ctx, win, Glyph::Edit, title, Some(&mut open), |ui| {
            ui.add(egui::Label::new(&self.text).wrap());
            ui.add_space(8.0);
            ui_util::footer_row(ui, |ui| {
                let r = ui_util::button_group(ui, &[(&Glyph::Save, t("Speichern", "Save"), true), (&Glyph::Delete, t("Verwerfen", "Discard"), true), (&Glyph::Cancel, t("Abbrechen", "Cancel"), true)]);
                pick = r.iter().position(|r| r.clicked()).map(|i| [Answer::Save, Answer::Discard, Answer::Back][i]);
            });
        });
        let answer = pick.or((!open).then_some(Answer::Back));
        if answer.is_some() {
            self.answer.set(answer);
        }
        answer.is_none()
    }
}

fn no_name() -> &'static str {
    t("Bitte einen Namen angeben.", "Please enter a name.")
}

fn view_only() -> &'static str {
    t("In diesem Bereich darfst du nur ansehen.", "You may only view in this area.")
}

/// Gleicher Inhalt und gleicher Bereich (der steht nicht im Inhalt).
fn same<T: Entry>(a: &T, b: &T) -> bool {
    same_id(a.scope(), b.scope()) && serde_json::to_value(a).ok() == serde_json::to_value(b).ok()
}

/// Gruppen derselben Art im selben Bereich: dort sind Namen eindeutig.
fn same_place<T: Entry>(a: &T, b: &T) -> bool {
    a.is_group() && a.proto() == b.proto() && same_id(a.scope(), b.scope())
}

/// Ordner und Verbindungen, denen der Eintrag zugeordnet ist.
fn users<'a, T: Entry>(app: &'a App, id: &str) -> (Vec<&'a Folder>, Vec<&'a Connection>) {
    (app.folders.iter().filter(|f| !f.deleted && T::in_folder(f, id)).collect(), app.conns.iter().filter(|c| !c.deleted && T::in_conn(c, id)).collect())
}

/// Abschnitt "Verwendet von": Ordner und Verbindungen mit ihrem Pfad.
fn used_by<T: Entry>(ui: &mut Ui, app: &App, id: &str) {
    let (folders, conns) = users::<T>(app, id);
    let n = folders.len() + conns.len();
    frame::section(ui, &if n == 0 { t("Verwendet von", "Used by").to_string() } else { tf("Verwendet von ({})", "Used by ({})", &[&n.to_string()]) });
    if n == 0 {
        ui.label(RichText::new(t("Noch keinem Ordner und keiner Verbindung zugeordnet.", "Not assigned to any folder or connection yet.")).weak());
        return;
    }
    let path = |folder: &str, last: Option<&str>| app.place_path(folder).iter().map(String::as_str).chain(last).collect::<Vec<_>>().join(" > ");
    let mut rows: Vec<(bool, String, String)> = folders.iter().map(|f| (false, f.icon.clone(), path(&f.id, None))).chain(conns.iter().map(|c| (true, app.conn_icon(&c.id, c.protocol), path(&c.parent, Some(&c.name))))).collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| natural_cmp(&a.2, &b.2)));
    ui.spacing_mut().item_spacing.y = 3.0;
    for (_, icon, text) in rows {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            icons::paint_icon_id(ui, r, &icon, &app.icon_tex, app.dark());
            ui.add(egui::Label::new(text).truncate());
        });
    }
}

/// Auswahl des Bereichs: Wurzel oder ein geschützter Ordner, in dem das Konto ändern darf, an der Stelle `at` (im
/// persönlichen Bereich nur er, `App::scope_choices`). Ein anderer Bereich (etwa eines Ordners, in dem das Konto nur
/// liest) steht zusätzlich da, damit er sich anzeigen lässt.
fn scope_combo(ui: &mut Ui, app: &App, at: &str, scope: &mut String, enabled: bool) {
    let mut opts = app.scope_choices(at);
    match opts.iter().find(|o| same_id(&o.0, scope)) {
        Some(o) => *scope = o.0.clone(),
        None => opts.push((scope.clone(), app.scope_name(scope))),
    }
    let w = (ui.available_width() - 4.0).min(320.0);
    ui.add_enabled_ui(enabled, |ui| ui_util::combo(ui, "group_scope", w, scope, &opts));
}

/// Prüft den Bereich eines Gruppeneintrags vor dem Speichern: das Konto muss dort ändern dürfen,
/// und wechselt er (nur Administratoren), darf der Eintrag nirgends außerhalb zugeordnet sein.
/// `uses`: Ordner bzw. Verbindungen (jeweils deren Ordner), denen der Eintrag zugeordnet ist.
fn check_scope(app: &App, old: Option<&str>, scope: &str, uses: &[String]) -> Result<(), String> {
    if !app.can_edit_in(scope) {
        return Err(crate::dbfile::rings::read_only());
    }
    if old.is_some_and(|o| !same_id(o, scope)) {
        if !app.is_admin() {
            return Err(t("Den Bereich ändern nur Administratoren.", "Only administrators can change the scope.").into());
        }
        let outside = uses.iter().filter(|f| !app.in_scope(scope, f)).count();
        if outside > 0 {
            return Err(tf(
                "Der Eintrag ist {} Ordnern oder Verbindungen außerhalb dieses Bereichs zugeordnet. Bitte die Zuordnungen dort erst entfernen.",
                "The entry is assigned to {} folders or connections outside this scope. Please remove those assignments first.",
                &[&outside.to_string()],
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{click_on, item_disabled, ui_frame};
    use crate::testutil::demo_app;

    type Items = Vec<(String, bool, Rect)>;

    fn click(app: &mut App, label: &str) -> Items {
        click_on(app, label, egui::PointerButton::Primary);
        ui_frame(app, Vec::new());
        ui_frame(app, Vec::new())
    }

    fn cred(name: &str, proto: Protocol) -> Credential {
        let mut c = Credential::new(proto, true);
        c.name = name.into();
        c.username = format!("{name}-user");
        c
    }

    /// Datenbank mit den Gruppen Eins und Zwei (RDP) und Drei (SSH), Fenster offen, Eins gewählt.
    fn open_one(app: &mut App) -> String {
        let one = cred("Eins", Protocol::Rdp);
        for c in [one.clone(), cred("Zwei", Protocol::Rdp), cred("Drei", Protocol::Putty)] {
            assert!(app.save_cred(c));
        }
        app.reload_all();
        app.dialogs.clear();
        crate::dialogs::credentials::open_selected(app, &one.id);
        for _ in 0..3 {
            ui_frame(app, Vec::new());
        }
        one.id
    }

    fn typed(app: &mut App, text: &str) {
        ui_frame(app, vec![egui::Event::Text(text.into())]);
        ui_frame(app, Vec::new());
    }

    /// Setzt den Fokus in das Feld mit diesem Inhalt.
    fn focus(app: &mut App, value: &str) {
        // Die Gruppe steht mit demselben Text links im Baum, das Feld weiter rechts
        let p = ui_frame(app, Vec::new()).into_iter().filter(|i| i.0 == value).map(|i| i.2.center()).max_by(|a, b| a.x.total_cmp(&b.x)).unwrap_or_else(|| panic!("{value} fehlt"));
        let press = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        ui_frame(app, vec![egui::Event::PointerMoved(p)]);
        ui_frame(app, vec![press(true)]);
        ui_frame(app, vec![press(false)]);
        let end = egui::Event::Key { key: egui::Key::End, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        ui_frame(app, vec![end]);
    }

    fn user(app: &App, name: &str) -> String {
        app.creds.iter().find(|c| c.is_group && c.name == name).map(|c| c.username.clone()).unwrap_or_else(|| panic!("{name} fehlt"))
    }

    /// Anklicken zeigt die Gruppe sofort bearbeitbar, "Anwenden" gibt es erst nach einer Änderung und
    /// lässt das Fenster offen, OK speichert und schließt.
    #[test]
    fn pick_change_apply_and_ok() {
        let (_g, mut app) = demo_app("grp-edit", None);
        open_one(&mut app);
        let items = ui_frame(&mut app, Vec::new());
        assert!(!items.iter().any(|i| i.0 == "Bearbeiten" && i.2.top() > 60.0), "kein Knopf Bearbeiten");
        assert_eq!(item_disabled(&items, "Anwenden"), Some(true), "nichts geändert");
        click(&mut app, "Zwei");
        assert!(app.new_dialogs.is_empty() && app.dialogs.len() == 1, "ohne Änderung keine Rückfrage");
        focus(&mut app, "Zwei-user");
        typed(&mut app, "X");
        let items = click(&mut app, "Anwenden");
        assert_eq!(user(&app, "Zwei"), "Zwei-userX");
        assert_eq!((app.dialogs.len(), item_disabled(&items, "Anwenden")), (1, Some(true)), "offen, wieder unverändert");
        focus(&mut app, "Zwei-userX");
        typed(&mut app, "Y");
        click(&mut app, "OK");
        assert_eq!((user(&app, "Zwei").as_str(), app.dialogs.len()), ("Zwei-userXY", 0));
    }

    /// Wechsel mit ungespeicherten Änderungen fragt: Abbrechen bleibt, Verwerfen und Speichern gehen
    /// weiter. Auch das Kreuz fragt, "Abbrechen" im Fenster verwirft.
    #[test]
    fn unsaved_changes_are_asked() {
        let (_g, mut app) = demo_app("grp-ask", None);
        open_one(&mut app);
        let change = |app: &mut App| {
            focus(app, "Eins-user");
            typed(app, "X");
        };
        change(&mut app);
        let items = click(&mut app, "Zwei");
        assert!(app.dialogs.len() == 2 && items.iter().any(|i| i.0 == "Verwerfen"), "{items:?}");
        // Die Rückfrage liegt über dem Fenster, beide haben "Abbrechen": hier per Esc
        let esc = || vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }];
        ui_frame(&mut app, esc());
        ui_frame(&mut app, Vec::new());
        let items = ui_frame(&mut app, Vec::new());
        assert!(app.dialogs.len() == 1 && items.iter().any(|i| i.0 == "Eins-userX"), "Eingabe noch da");
        click(&mut app, "Zwei");
        let items = click(&mut app, "Verwerfen");
        assert!(app.dialogs.len() == 1 && items.iter().any(|i| i.0 == "Zwei-user"), "gewechselt: {items:?}");
        assert_eq!(user(&app, "Eins"), "Eins-user", "verworfen");
        click(&mut app, "Eins");
        change(&mut app);
        click(&mut app, "Drei");
        let items = click(&mut app, "Speichern");
        assert_eq!(user(&app, "Eins"), "Eins-userX", "gespeichert");
        assert!(app.dialogs.len() == 1 && items.iter().any(|i| i.0 == "Drei-user"), "danach Drei: {items:?}");
        // Kreuz (Esc) mit Änderung fragt, das Fenster bleibt so lange
        focus(&mut app, "Drei-user");
        typed(&mut app, "X");
        ui_frame(&mut app, esc());
        ui_frame(&mut app, Vec::new());
        assert_eq!(app.dialogs.len(), 2, "Rückfrage");
        click(&mut app, "Verwerfen");
        assert!(app.dialogs.is_empty() && user(&app, "Drei") == "Drei-user");
    }

    /// "Kopieren" legt eine Gruppe mit gleichem Inhalt und freiem Namen an, gespeichert erst mit OK.
    #[test]
    fn copy_gets_a_free_name() {
        let (_g, mut app) = demo_app("grp-copy", None);
        let id = open_one(&mut app);
        for want in ["Eins - Kopie", "Eins - Kopie 2"] {
            click(&mut app, "Eins");
            let n = app.creds.len();
            // "Kopieren" steht auch im Menü der Zeile oben nur bei offenem Menü
            click(&mut app, "Kopieren");
            assert_eq!(app.creds.len(), n, "noch nicht gespeichert");
            click(&mut app, "Anwenden");
            assert_eq!(user(&app, want), "Eins-user");
            assert!(app.creds.iter().filter(|c| same_id(&c.id, &id)).count() == 1);
        }
    }

    /// Anzeigen allein ändert nichts: für keine Art gelten Vorgaben oder gespeicherte Einträge als
    /// geändert, auch nicht im Fenster eines Lesers.
    #[test]
    fn showing_is_not_a_change() {
        fn check<T: Entry>(app: &mut App, who: &str) {
            for proto in Protocol::ALL {
                let mut d = Groups::<T>::new_in(app, ROOT_FOLDER);
                d.proto = proto;
                d.start_new();
                let ctx = egui::Context::default();
                for _ in 0..4 {
                    let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 900.0))), ..Default::default() };
                    ctx.run_ui(raw, |ui| {
                        let ctx = ui.ctx().clone();
                        assert!(d.show(&ctx, app));
                    })
                    .textures_delta
                    .clear();
                }
                assert!(!d.dirty(), "{who}: {proto:?}");
            }
        }
        for who in [None, Some("leser")] {
            let (_g, mut app) = demo_app("grp-show", who);
            app.reload_all();
            check::<Credential>(&mut app, who.unwrap_or("admin"));
            check::<SettingProfile>(&mut app, who.unwrap_or("admin"));
        }
    }

    /// Ohne eigene Änderung zeigt das Fenster, was ein anderer PC speichert, mit Änderung bleibt die
    /// Eingabe stehen; ein gelöschter Eintrag verschwindet auch rechts.
    #[test]
    fn follows_the_database() {
        let (_g, mut app) = demo_app("grp-follow", None);
        let id = open_one(&mut app);
        let mut d = Groups::<Credential>::new_in(&app, ROOT_FOLDER);
        d.select(&app, Protocol::Rdp, Some(&id));
        d.seen = d.draft.clone();
        let mut c = app.cred(&id).cloned().unwrap();
        c.username = "fremd".into();
        app.save_cred(c.clone());
        d.follow(&app);
        assert_eq!(d.draft.as_ref().unwrap().username, "fremd");
        d.seen = d.draft.clone();
        d.draft.as_mut().unwrap().domain = "meine".into();
        c.username = "noch einer".into();
        app.save_cred(c);
        d.follow(&app);
        assert_eq!(d.draft.as_ref().unwrap().domain, "meine", "Eingabe bleibt");
        // Anmeldedaten werden nie aus zwei Ständen gemischt: erst melden, noch einmal speichern überschreibt
        assert!(d.save(&mut app).is_err());
        assert_eq!((app.cred(&id).unwrap().username.as_str(), d.draft.as_ref().unwrap().domain.as_str()), ("noch einer", "meine"));
        d.save(&mut app).unwrap();
        assert_eq!(app.cred(&id).unwrap().username, "fremd");
        d.seen = d.draft.clone();
        app.delete_cred(&id);
        d.follow(&app);
        assert!(d.draft.is_none());
    }

    /// Suche filtert den Baum nach Gruppe und Art, auch in zugeklappten.
    #[test]
    fn search_filters_the_tree() {
        let (_g, mut app) = demo_app("grp-find", None);
        open_one(&mut app);
        for (search, there, gone) in [("", ["Eins", "Drei"], "-"), ("dre", ["Drei", "Drei"], "Zwei"), ("rdp", ["Eins", "Zwei"], "Drei")] {
            app.dialogs.clear();
            let mut d = Groups::<Credential>::new_in(&app, ROOT_FOLDER);
            d.search = search.into();
            if !search.is_empty() {
                d.closed = Protocol::ALL.into_iter().collect();
            }
            app.open_dialog(Box::new(d));
            ui_frame(&mut app, Vec::new());
            let items = ui_frame(&mut app, Vec::new());
            let has = |l: &str| items.iter().any(|i| i.0 == l);
            assert!(there.iter().all(|l| has(l)) && !has(gone), "{search}: {items:?}");
        }
    }
}
