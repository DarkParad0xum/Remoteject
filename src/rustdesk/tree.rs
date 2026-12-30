//! Abschnitt "RustDesk" im Verbindungsbaum: Kopfzeile, Adressbücher, Geräte. Eigene Zeilen statt
//! `Node`, damit Entf, F2, Ziehen und das Verbindungsmenü hier nie greifen. Gezogen wird hier nur
//! ein Gerät der Geräteliste auf ein Adressbuch (`State::drag`) und der ganze Abschnitt an der Kopfzeile (`sections`).

use super::{connect, refresh, toggle, Kind};
use crate::app::App;
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::mainui::{dotted_h, dotted_v, icon_in_row, mi, tree_font, tree_row_h, INDENT};
use egui::{pos2, vec2, Align2, Rect, Response, Sense, Stroke, StrokeKind, Ui};

/// Zeile im Abschnitt, über Stellen in `State::books` (Namen holt erst das Zeichnen).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Line {
    Head,
    /// Adressbuch, offen, letztes seiner Ebene
    Book(usize, bool, bool),
    /// Adressbuch, Gerät, letztes Gerät, letztes Adressbuch
    Device(usize, usize, bool, bool),
}

/// Sichtbare Zeilen von oben nach unten. Beim Suchen nur Treffer mit ihrem Adressbuch, alles
/// aufgeklappt; ohne Treffer keine, auch keine Kopfzeile.
pub fn lines(app: &App) -> Vec<Line> {
    if !super::visible(app) {
        return Vec::new();
    }
    let s = &app.rustdesk;
    let q = app.search.trim().to_lowercase();
    let searching = !q.is_empty();
    let notes = app.cfg_bool("SearchDescription");
    let mut v = vec![Line::Head];
    if !super::configured(app) {
        return if searching { Vec::new() } else { v };
    }
    if s.collapsed && !searching {
        return v;
    }
    let books: Vec<(usize, Vec<usize>)> = s
        .books
        .iter()
        .enumerate()
        .filter(|(_, b)| b.shown)
        .map(|(bi, b)| (bi, b.devices.iter().enumerate().filter(|(_, d)| !searching || d.matches(&q, notes)).map(|(di, _)| di).collect::<Vec<_>>()))
        .filter(|(_, d)| !searching || !d.is_empty())
        .collect();
    if searching && books.is_empty() {
        return Vec::new();
    }
    let n = books.len();
    for (i, (bi, devices)) in books.into_iter().enumerate() {
        let open = searching || s.open.contains(&s.books[bi].guid);
        let last = i + 1 == n;
        v.push(Line::Book(bi, open, last));
        if open {
            let m = devices.len();
            v.extend(devices.into_iter().enumerate().map(|(j, di)| Line::Device(bi, di, j + 1 == m, last)));
        }
    }
    v
}

/// Die Markierung gilt nur für eine Zeile, die auch dasteht: sonst startete Enter ein Gerät, das
/// zugeklappt oder durch die Suche verschwunden ist.
pub fn drop_hidden_selection(app: &mut App, lines: &[Line]) {
    let s = &mut app.rustdesk;
    let Some((guid, id)) = &s.selected else { return };
    let there = |l: &Line| matches!(*l, Line::Device(b, d, ..) if s.books[b].guid == *guid && s.books[b].devices[d].id == *id);
    if !lines.iter().any(there) {
        s.selected = None;
    }
}

/// Aussehen einer Zeile; `open`: Kästchen zum Klappen, `guide`: Linie der Ebene darüber geht weiter.
pub(crate) struct Look<'a> {
    pub depth: usize,
    pub last: bool,
    pub guide: bool,
    pub open: Option<bool>,
    pub glyph: Glyph,
    pub text: &'a str,
    pub selected: bool,
    pub drag: bool,
    /// Blasse Schrift
    pub weak: bool,
    pub key: String,
}

/// Zeichnet die Zeile wie `mainui::draw_row`. Liefert, ob das Kästchen geklickt wurde, die Antwort
/// der Zeile und das Ende des Textes; `None`: außerhalb des sichtbaren Teils, nur Platz belegt.
pub(crate) fn row(app: &App, ui: &mut Ui, l: &Look) -> Option<(bool, Response, f32)> {
    let pal = app.pal;
    let font = tree_font(app, false);
    let row_h = tree_row_h(ui.ctx(), &font);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let p = ui.painter().clone();
    let line_col = pal.tree_line;
    let cx = |d: usize| (rect.left() + 12.0 + d as f32 * INDENT).round() + 0.5;
    let cy = rect.center().y.round() + 0.5;
    if l.guide {
        dotted_v(&p, cx(1), rect.top(), rect.bottom(), line_col);
    }
    let bx = cx(l.depth);
    if l.depth > 0 {
        dotted_v(&p, bx, rect.top(), if l.last { cy } else { rect.bottom() }, line_col);
    }
    dotted_h(&p, bx, bx + 10.0, cy, line_col);
    let mut clicked = false;
    if let Some(open) = l.open {
        let b = Rect::from_center_size(pos2(bx, cy), vec2(9.0, 9.0));
        p.rect(b, 0.0, pal.tree_bg, Stroke::new(1.0, pal.border), StrokeKind::Inside);
        p.line_segment([pos2(b.left() + 2.0, cy), pos2(b.right() - 2.0, cy)], Stroke::new(1.0, pal.text));
        if !open {
            p.line_segment([pos2(bx, b.top() + 2.0), pos2(bx, b.bottom() - 2.0)], Stroke::new(1.0, pal.text));
        }
        let hit = ui.interact(b.expand(2.0), ui.scope_id().with(("rd_exp", &l.key)), Sense::click());
        crate::ui_util::name_button(&hit, &crate::mainui::fold_name(open, l.text));
        clicked = hit.clicked();
    }
    let icon = icon_in_row(rect, bx + 10.0);
    icons::paint(&p, icon, l.glyph, pal.dark);
    let galley = p.layout_no_wrap(l.text.to_string(), font.clone(), pal.text);
    let tx = icon.right() + 3.0;
    let text_rect = Rect::from_min_size(pos2(tx - 1.0, rect.top()), vec2(galley.size().x + 3.0, row_h));
    let resp = ui.interact(text_rect.union(icon), ui.scope_id().with(("rd_row", &l.key)), if l.drag { Sense::click_and_drag() } else { Sense::click() });
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TreeItem, true, l.text));
    if l.selected {
        p.rect_filled(text_rect, 0.0, pal.select);
    }
    p.text(pos2(tx + 1.0, rect.center().y), Align2::LEFT_CENTER, l.text, font, if l.selected { pal.select_text } else if l.weak { pal.text_weak } else { pal.text });
    Some((clicked, resp, text_rect.right()))
}

pub fn draw(app: &mut App, ui: &mut Ui, lines: &[Line]) {
    let (down, released) = ui.input(|i| (i.pointer.any_down(), i.pointer.any_released()));
    if !down && !released {
        app.rustdesk.drag = None;
    }
    for l in lines {
        match *l {
            Line::Head => head(app, ui),
            Line::Book(b, open, last) => book(app, ui, b, open, last),
            Line::Device(b, d, last, last_book) => device(app, ui, b, d, last, !last_book),
        }
    }
    if released {
        app.rustdesk.drag = None;
    }
    if app.rustdesk.drag.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        // Die Geräteliste ist lang
        crate::sections::edge_scroll(ui);
    }
}

/// Gezogenes Gerät über dieser Zeile: Rahmen um ein Adressbuch, in das es darf; losgelassen folgt
/// die Rückfrage (oder der Grund, warum nicht).
fn drop_here(app: &mut App, ui: &Ui, resp: &Response, b: usize) {
    let Some(bk) = app.rustdesk.books.get(b).filter(|bk| bk.guid != super::DEVICE_LIST) else { return };
    if app.rustdesk.drag.is_none() || !resp.contains_pointer() {
        return;
    }
    if bk.writable {
        ui.painter().rect_stroke(resp.rect.expand(1.0), 0.0, Stroke::new(1.0, app.pal.accent), StrokeKind::Inside);
    }
    if ui.input(|i| i.pointer.any_released()) {
        let guid = bk.guid.clone();
        if let Some(id) = app.rustdesk.drag.take() {
            super::add::propose(app, &id, &guid);
        }
    }
}

/// Kopfzeile ohne Zugang: Hinweis, Doppelklick führt zu den Einstellungen.
fn head_unconfigured(app: &mut App, ui: &mut Ui) {
    let look = Look { depth: 0, last: true, guide: false, open: None, glyph: Glyph::RustDesk, text: "RustDesk", selected: false, drag: true, weak: false, key: "head".into() };
    let Some((_, resp, end)) = row(app, ui, &look) else { return };
    crate::sections::grab(app, &resp, crate::sections::Section::RustDesk);
    let font = tree_font(app, false);
    ui.painter().text(pos2(end + 5.0, resp.rect.center().y), Align2::LEFT_CENTER, t("nicht eingerichtet", "not set up"), font, app.pal.text_weak);
    let resp = resp.on_hover_text(t("Doppelklick: Adresse und Token des RustDesk-Servers eintragen", "Double click: enter address and token of the RustDesk server"));
    if resp.double_clicked() {
        crate::dialogs::options::open_page(app, crate::dialogs::options::Page::RustDesk);
    }
    resp.context_menu(|ui| {
        if mi(ui, Glyph::Wrench, t("Einrichten ...", "Set up ...")) {
            crate::dialogs::options::open_page(app, crate::dialogs::options::Page::RustDesk);
        }
        if mi(ui, Glyph::Close, t("Ausblenden", "Hide")) {
            app.set_cfg_bool("ShowRustDesk", false);
        }
    });
}

fn head(app: &mut App, ui: &mut Ui) {
    if !super::configured(app) {
        return head_unconfigured(app, ui);
    }
    let open = !app.rustdesk.collapsed || !app.search.trim().is_empty();
    let look = Look { depth: 0, last: true, guide: false, open: Some(open), glyph: Glyph::RustDesk, text: "RustDesk", selected: false, drag: true, weak: false, key: "head".into() };
    let Some((clicked, resp, end)) = row(app, ui, &look) else { return };
    crate::sections::grab(app, &resp, crate::sections::Section::RustDesk);
    // Stand rechts neben dem Namen: Warnzeichen mit Grund, sonst "lädt ..." beim ersten Abruf
    let y = resp.rect.center().y;
    if let Some(e) = app.rustdesk.error.clone() {
        let r = Rect::from_center_size(pos2(end + 11.0, y), vec2(13.0, 13.0));
        icons::paint(ui.painter(), r, Glyph::Warning, app.pal.dark);
        let w = ui.interact(r.expand(2.0), ui.scope_id().with("rd_warn"), Sense::hover());
        w.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &e));
        w.on_hover_text(&e);
    } else if app.rustdesk.loading() && app.rustdesk.books.is_empty() {
        let font = tree_font(app, false);
        ui.painter().text(pos2(end + 5.0, y), Align2::LEFT_CENTER, t("lädt ...", "loading ..."), font, app.pal.text_weak);
    }
    let (n, all) = (app.rustdesk.books.iter().filter(|b| b.shown).count(), app.rustdesk.books.len());
    let resp = if n < all { resp.on_hover_text(tf("{} von {} Adressbüchern angezeigt", "{} of {} address books shown", &[&n.to_string(), &all.to_string()])) } else { resp };
    if clicked || resp.double_clicked() {
        toggle(app, None);
    }
    resp.context_menu(|ui| {
        refresh_item(app, ui);
        if mi(ui, Glyph::Folder, t("Adressbücher auswählen ...", "Choose address books ...")) {
            super::select::open(app);
        }
        if mi(ui, Glyph::Wrench, t("Einrichten ...", "Set up ...")) {
            crate::dialogs::options::open_page(app, crate::dialogs::options::Page::RustDesk);
        }
    });
}

fn refresh_item(app: &mut App, ui: &mut Ui) {
    if mi(ui, Glyph::Refresh, t("Aktualisieren", "Refresh")) {
        refresh(app);
    }
}

fn book(app: &mut App, ui: &mut Ui, b: usize, open: bool, last: bool) {
    let Some(bk) = app.rustdesk.books.get(b) else { return };
    let (guid, name, n) = (bk.guid.clone(), bk.name.clone(), bk.devices.len());
    let look = Look { depth: 1, last, guide: false, open: (n > 0).then_some(open), glyph: if guid == super::DEVICE_LIST { Glyph::Network } else { Glyph::Folder }, text: &name, selected: false, drag: false, weak: false, key: format!("b{guid}") };
    let Some((clicked, resp, _)) = row(app, ui, &look) else { return };
    drop_here(app, ui, &resp, b);
    let resp = resp.on_hover_text(if n == 1 { t("1 Gerät", "1 device").to_string() } else { tf("{} Geräte", "{} devices", &[&n.to_string()]) });
    if clicked || resp.double_clicked() {
        toggle(app, Some(&guid));
    }
    resp.context_menu(|ui| refresh_item(app, ui));
}

/// Hinweis beim Drüberfahren, nur was das Adressbuch hergibt.
fn hint(d: &super::Device) -> String {
    let tags = d.tags.join(", ");
    [
        ("ID", d.id.as_str()),
        (t("PC-Name", "Host name"), &d.hostname),
        (t("Benutzer", "User"), &d.username),
        (t("System", "System"), &d.platform),
        ("Tags", &tags),
        (t("Gerätegruppe", "Device group"), &d.group),
        (t("Zugeordnet", "Assigned to"), &d.owner),
        (t("Zuletzt online", "Last online"), &d.last_online),
        (t("Notiz", "Note"), &d.note),
    ]
    .iter()
    .filter(|(_, v)| !v.is_empty())
    .map(|(k, v)| format!("{k}: {v}"))
    .collect::<Vec<_>>()
    .join("\n")
}

fn device(app: &mut App, ui: &mut Ui, b: usize, d: usize, last: bool, guide: bool) {
    let Some((guid, dev)) = app.rustdesk.books.get(b).and_then(|bk| bk.devices.get(d).map(|x| (bk.guid.clone(), x))) else { return };
    let (id, name) = (dev.id.clone(), dev.label());
    let selected = app.selected.is_none() && app.rustdesk.selected.as_ref().is_some_and(|(g, i)| *g == guid && *i == id);
    // Die Stelle gehört in den Schlüssel: dasselbe Gerät kann im Adressbuch doppelt stehen
    let look = Look { depth: 2, last, guide, open: None, glyph: Glyph::Monitor, text: &name, selected, drag: guid == super::DEVICE_LIST, weak: false, key: format!("d{guid}/{d}/{id}") };
    let Some((_, resp, _)) = row(app, ui, &look) else { return };
    if look.drag && resp.drag_started() {
        app.rustdesk.drag = Some(id.clone());
    }
    drop_here(app, ui, &resp, b);
    let resp = if resp.hovered() {
        let text = app.rustdesk.books.get(b).and_then(|bk| bk.devices.get(d)).map(hint).unwrap_or_default();
        resp.on_hover_text(text)
    } else {
        resp
    };
    if resp.clicked() || resp.secondary_clicked() {
        app.selected = None;
        app.selected_fav = false;
        app.remotehelp.selected = None;
        app.rustdesk.selected = Some((guid.clone(), id.clone()));
    }
    if resp.double_clicked() {
        connect(app, &guid, &id, Kind::Control);
    }
    resp.context_menu(|ui| {
        if mi(ui, Glyph::Connect, t("Verbinden", "Connect")) {
            connect(app, &guid, &id, Kind::Control);
        }
        if mi(ui, Glyph::Open, t("Dateiübertragung", "File transfer")) {
            connect(app, &guid, &id, Kind::Files);
        }
        if mi(ui, Glyph::Terminal, "Terminal") {
            connect(app, &guid, &id, Kind::Terminal);
        }
        ui.separator();
        if guid == super::DEVICE_LIST && mi(ui, Glyph::Add, t("In Adressbuch aufnehmen ...", "Add to address book ...")) {
            super::add::open(app, &id);
        }
        if mi(ui, Glyph::Copy, t("ID kopieren", "Copy ID")) {
            ui.ctx().copy_text(id.clone());
        }
        refresh_item(app, ui);
    });
}
