//! Abschnitt "Remotehilfe" im Verbindungsbaum: Kopfzeile, Ordner (Unter-OUs), Computer. Eigene Zeilen
//! statt `Node`, damit Entf, F2, Ziehen und das Verbindungsmenü hier nie greifen.

use super::{connect, refresh, title, toggle, Pc, State};
use crate::app::App;
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::mainui::{mi, tree_font};
use crate::rustdesk::tree::{row, Look};
use egui::{pos2, vec2, Align2, Rect, Sense, Ui};

/// Zeile im Abschnitt, über Stellen in `State::groups`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Line {
    Head,
    /// Ordner, offen, letzter
    Group(usize, bool, bool),
    /// Ordner, Computer, letzter Computer, letzter Ordner
    Pc(usize, usize, bool, bool),
}

/// Sichtbare Zeilen von oben nach unten. Beim Suchen nur Treffer mit ihrem Ordner, alles
/// aufgeklappt; ohne Treffer keine, auch keine Kopfzeile.
pub fn lines(app: &App) -> Vec<Line> {
    if !super::visible(app) {
        return Vec::new();
    }
    let s = &app.remotehelp;
    let q = app.search.trim().to_lowercase();
    let searching = !q.is_empty();
    let mut v = vec![Line::Head];
    if s.collapsed && !searching {
        return v;
    }
    let groups: Vec<(usize, Vec<usize>)> = s
        .groups
        .iter()
        .enumerate()
        .map(|(gi, g)| (gi, g.pcs.iter().enumerate().filter(|(_, p)| !searching || s.matches(p, &q)).map(|(pi, _)| pi).collect::<Vec<_>>()))
        .filter(|(_, p)| !searching || !p.is_empty())
        .collect();
    if searching && groups.is_empty() {
        return Vec::new();
    }
    let n = groups.len();
    for (i, (gi, pcs)) in groups.into_iter().enumerate() {
        let open = searching || s.open.contains(&s.groups[gi].name);
        let last = i + 1 == n;
        v.push(Line::Group(gi, open, last));
        if open {
            let m = pcs.len();
            v.extend(pcs.into_iter().enumerate().map(|(j, pi)| Line::Pc(gi, pi, j + 1 == m, last)));
        }
    }
    v
}

/// Die Markierung gilt nur für eine Zeile, die auch dasteht, sonst wirkte Enter auf Unsichtbares.
pub fn drop_hidden_selection(app: &mut App, lines: &[Line]) {
    let s = &mut app.remotehelp;
    let Some(name) = &s.selected else { return };
    if !lines.iter().any(|l| matches!(*l, Line::Pc(g, p, ..) if s.groups[g].pcs[p].name == *name)) {
        s.selected = None;
    }
}

pub fn draw(app: &mut App, ui: &mut Ui, lines: &[Line]) {
    for l in lines {
        match *l {
            Line::Head => head(app, ui),
            Line::Group(g, open, last) => group(app, ui, g, open, last),
            Line::Pc(g, p, last, last_group) => pc(app, ui, g, p, last, !last_group),
        }
    }
}

fn setup(app: &mut App) {
    crate::dialogs::dbsettings::open_page(app, crate::dialogs::dbsettings::Page::RemoteHelp);
}

fn head(app: &mut App, ui: &mut Ui) {
    let ready = super::configured(app);
    let open = !app.remotehelp.collapsed || !app.search.trim().is_empty();
    let look = Look { depth: 0, last: true, guide: false, open: ready.then_some(open), glyph: Glyph::RemoteHelp, text: title(), selected: false, drag: true, weak: false, key: "rh-head".into() };
    let Some((clicked, resp, end)) = row(app, ui, &look) else { return };
    crate::sections::grab(app, &resp, crate::sections::Section::RemoteHelp);
    // Stand rechts neben dem Namen: Warnzeichen mit Grund, sonst ein kurzes Wort
    let y = resp.rect.center().y;
    let said = if !ready {
        Some(t("nicht eingerichtet", "not set up"))
    } else {
        (app.remotehelp.loading() && app.remotehelp.groups.is_empty()).then(|| t("lädt ...", "loading ..."))
    };
    if let Some(e) = app.remotehelp.error.clone().filter(|_| ready) {
        let r = Rect::from_center_size(pos2(end + 11.0, y), vec2(13.0, 13.0));
        icons::paint(ui.painter(), r, Glyph::Warning, app.pal.dark);
        let w = ui.interact(r.expand(2.0), ui.scope_id().with("rh_warn"), Sense::hover());
        w.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &e));
        w.on_hover_text(&e);
    } else if let Some(text) = said {
        ui.painter().text(pos2(end + 5.0, y), Align2::LEFT_CENTER, text, tree_font(app, false), app.pal.text_weak);
    }
    let resp = if ready { resp } else { resp.on_hover_text(t("Doppelklick: OUs mit den Computern eintragen", "Double click: enter the OUs with the computers")) };
    if clicked || resp.double_clicked() {
        if ready { toggle(app, None) } else { setup(app) }
    }
    resp.context_menu(|ui| {
        if ready {
            refresh_item(app, ui);
        }
        if mi(ui, Glyph::Wrench, t("Einrichten ...", "Set up ...")) {
            setup(app);
        }
        if mi(ui, Glyph::User, t("AD-Konto ...", "AD account ...")) {
            crate::dialogs::options::open_page(app, crate::dialogs::options::Page::RemoteHelp);
        }
        if mi(ui, Glyph::Close, t("Ausblenden", "Hide")) {
            app.set_cfg_bool("ShowRemoteHelp", false);
        }
    });
}

fn refresh_item(app: &mut App, ui: &mut Ui) {
    if mi(ui, Glyph::Refresh, t("Aktualisieren", "Refresh")) {
        refresh(app);
    }
}

fn group(app: &mut App, ui: &mut Ui, g: usize, open: bool, last: bool) {
    let Some(gr) = app.remotehelp.groups.get(g) else { return };
    let (name, n) = (gr.name.clone(), gr.pcs.len());
    let look = Look { depth: 1, last, guide: false, open: Some(open), glyph: Glyph::Folder, text: &name, selected: false, drag: false, weak: false, key: format!("rh-g{name}") };
    let Some((clicked, resp, _)) = row(app, ui, &look) else { return };
    let resp = resp.on_hover_text(if n == 1 { t("1 Computer", "1 computer").to_string() } else { tf("{} Computer", "{} computers", &[&n.to_string()]) });
    if clicked || resp.double_clicked() {
        toggle(app, Some(&name));
    }
    resp.context_menu(|ui| refresh_item(app, ui));
}

/// Hinweis beim Drüberfahren, nur was bekannt ist.
pub(super) fn hint(s: &State, p: &Pc) -> String {
    let (online, users) = match s.status(p) {
        None => ("", String::new()),
        Some(x) if !x.online => (t("nicht erreichbar", "not reachable"), String::new()),
        Some(x) => (
            t("erreichbar", "reachable"),
            match x.users.as_deref() {
                None => t("nicht lesbar", "not readable").to_string(),
                Some([]) => t("niemand", "nobody").to_string(),
                Some(v) => v.iter().map(|u| if u.domain.is_empty() { u.name.clone() } else { format!("{}\\{}", u.domain, u.name) }).collect::<Vec<_>>().join(", "),
            },
        ),
    };
    [
        (t("PC-Name", "Host name"), p.target()),
        (t("Beschreibung", "Description"), &p.description),
        (t("Status", "Status"), online),
        (t("Angemeldet", "Signed in"), &users),
        (t("System", "System"), &p.os),
        (t("Zuletzt an der Domäne (etwa)", "Last seen in the domain (approx.)"), &p.last_seen),
    ]
    .iter()
    .filter(|(_, v)| !v.is_empty())
    .map(|(k, v)| format!("{k}: {v}"))
    .collect::<Vec<_>>()
    .join("\n")
}

fn pc(app: &mut App, ui: &mut Ui, g: usize, p: usize, last: bool, guide: bool) {
    let Some(x) = app.remotehelp.groups.get(g).and_then(|gr| gr.pcs.get(p)) else { return };
    let s = &app.remotehelp;
    let (name, label) = (x.name.clone(), s.label(x));
    let weak = s.status(x).is_some_and(|v| !v.online);
    let glyph = if s.ready(x) { Glyph::MonitorReady } else { Glyph::Monitor };
    let asking = s.connecting.as_ref().is_some_and(|c| c.0.name == name);
    let selected = app.selected.is_none() && s.selected.as_ref() == Some(&name);
    let look = Look { depth: 2, last, guide, open: None, glyph, text: &label, selected, drag: false, weak, key: format!("rh-p{name}") };
    let Some((_, resp, end)) = row(app, ui, &look) else { return };
    if asking {
        ui.painter().text(pos2(end + 5.0, resp.rect.center().y), Align2::LEFT_CENTER, t("verbindet ...", "connecting ..."), tree_font(app, false), app.pal.text_weak);
    }
    let resp = if resp.hovered() {
        let text = app.remotehelp.pc(&name).map(|x| hint(&app.remotehelp, x)).unwrap_or_default();
        resp.on_hover_text(text)
    } else {
        resp
    };
    if resp.clicked() || resp.secondary_clicked() {
        app.selected = None;
        app.selected_fav = false;
        app.rustdesk.selected = None;
        app.remotehelp.selected = Some(name.clone());
    }
    if resp.double_clicked() {
        connect(app, &name);
    }
    resp.context_menu(|ui| {
        if mi(ui, Glyph::RemoteHelp, t("Remoteunterstützung anbieten", "Offer remote assistance")) {
            connect(app, &name);
        }
        ui.separator();
        if mi(ui, Glyph::Copy, t("PC-Name kopieren", "Copy host name")) {
            ui.ctx().copy_text(name.clone());
        }
        refresh_item(app, ui);
    });
}
