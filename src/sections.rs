//! Abschnitte des Verbindungsbaums (Favoriten, Persönlicher Bereich, RustDesk, Remotehilfe, Verbindungen): Reihenfolge und
//! Verschieben, durch Ziehen der Kopfzeile oder über das Menü Ansicht. Ein neuer Abschnitt kommt in `ALL` dazu.

use crate::app::App;
use egui::{Rect, Response, Stroke, Ui};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Favorites,
    Personal,
    RustDesk,
    RemoteHelp,
    /// Der Baum der gemeinsamen Datenbank
    Team,
}

/// Reihenfolge von oben nach unten, Namen aus `ALL` mit Komma dazwischen. Leer: noch nie verschoben, dann gelten die
/// früheren Schalter "über" und "unter den Verbindungen" (`old_key`).
pub const ORDER_KEY: &str = "TreeSections";

/// Alle Abschnitte in der Reihenfolge ab Werk. Die Namen stehen in Konten und ändern sich nie.
const ALL: [(&str, Section); 5] =
    [("Favorites", Section::Favorites), ("Personal", Section::Personal), ("RustDesk", Section::RustDesk), ("RemoteHelp", Section::RemoteHelp), ("Connections", Section::Team)];

/// So nah am Rand läuft der Baum beim Ziehen mit
const EDGE: f32 = 24.0;

#[derive(Default)]
pub struct State {
    /// Abschnitte, die gerade im Baum stehen, von oben nach unten
    pub shown: Vec<Section>,
    /// Abschnitt, der gerade gezogen wird
    pub drag: Option<Section>,
}

/// Platz eines gezeichneten Abschnitts, Kopfzeile bis letzte Zeile.
pub struct Placed {
    pub section: Section,
    pub rect: Rect,
}

/// Schalter bis 1.11: "Bottom" hieß unter den Verbindungen, alles andere darüber.
fn old_key(s: Section) -> Option<&'static str> {
    match s {
        Section::Favorites => Some("FavoritesPosition"),
        Section::Personal => Some("PersonalPosition"),
        Section::RustDesk => Some("RustDeskPosition"),
        Section::RemoteHelp => Some("RemoteHelpPosition"),
        Section::Team => None,
    }
}

fn read(setting: &str, below: impl Fn(Section) -> bool) -> Vec<Section> {
    if setting.trim().is_empty() {
        let (down, up): (Vec<Section>, Vec<Section>) = ALL.iter().map(|a| a.1).filter(|s| *s != Section::Team).partition(|s| below(*s));
        return up.into_iter().chain([Section::Team]).chain(down).collect();
    }
    let by_name = |n: &str| ALL.iter().find(|a| a.0 == n).map(|a| a.1);
    frameject::toolbar::order(setting, &ALL.map(|a| a.0)).into_iter().filter_map(by_name).collect()
}

fn write(order: &[Section]) -> String {
    order.iter().filter_map(|s| ALL.iter().find(|a| a.1 == *s)).map(|a| a.0).collect::<Vec<_>>().join(",")
}

/// Reihenfolge aller Abschnitte, auch der ausgeblendeten.
pub fn order(app: &App) -> Vec<Section> {
    read(&app.cfg_str(ORDER_KEY), |s| old_key(s).is_some_and(|k| app.cfg_str(k) == "Bottom"))
}

pub fn is_default(app: &App) -> bool {
    order(app).into_iter().eq(ALL.map(|a| a.1))
}

pub fn reset(app: &mut App) {
    app.set_cfg(ORDER_KEY, &write(&ALL.map(|a| a.1)));
}

/// `s` vor den sichtbaren Abschnitt an Stelle `slot` von `shown`, dahinter ans Ende der sichtbaren. Ausgeblendete behalten
/// ihren Platz zwischen den anderen. `None`: dort steht er schon.
fn moved(order: &[Section], shown: &[Section], s: Section, slot: usize) -> Option<Vec<Section>> {
    let from = shown.iter().position(|x| *x == s)?;
    if slot == from || slot == from + 1 || slot > shown.len() {
        return None;
    }
    let mut v: Vec<Section> = order.iter().copied().filter(|x| *x != s).collect();
    let at = |x: Section| v.iter().position(|y| *y == x);
    let to = match shown.get(slot) {
        Some(next) => at(*next)?,
        None => at(*shown.last()?)? + 1,
    };
    v.insert(to, s);
    Some(v)
}

/// Reihenfolge nach einem Schritt nach oben oder unten, vorbei am nächsten sichtbaren Abschnitt.
fn stepped(app: &App, s: Section, up: bool) -> Option<Vec<Section>> {
    let shown = &app.sections.shown;
    let from = shown.iter().position(|x| *x == s)?;
    moved(&order(app), shown, s, if up { from.checked_sub(1)? } else { from + 2 })
}

pub fn can_step(app: &App, s: Section, up: bool) -> bool {
    stepped(app, s, up).is_some()
}

pub fn step(app: &mut App, s: Section, up: bool) {
    if let Some(v) = stepped(app, s, up) {
        app.set_cfg(ORDER_KEY, &write(&v));
    }
}

/// Kopfzeile eines Abschnitts: ab hier wird er gezogen.
pub fn grab(app: &mut App, resp: &Response, s: Section) {
    if resp.drag_started_by(egui::PointerButton::Primary) {
        app.sections.drag = Some(s);
    }
}

/// Höhe der Einfügelinie vor dem Abschnitt `i`, bei `i == len` unter dem letzten.
fn gap(placed: &[Placed], i: usize) -> Option<f32> {
    let above = i.checked_sub(1).and_then(|p| placed.get(p)).map(|p| p.rect.bottom());
    let below = placed.get(i).map(|p| p.rect.top());
    match (above, below) {
        (Some(a), Some(b)) => Some((a + b) / 2.0),
        (a, b) => a.map(|y| y + 3.0).or(b),
    }
}

/// Nach dem Zeichnen aller Abschnitte: Einfügelinie an der nächsten sichtbaren Lücke, Loslassen verschiebt dorthin. Ohne
/// Linie (alte Stelle, neben dem Baum, Lücke nicht im Bild) passiert nichts, Esc bricht ab.
pub fn drag(app: &mut App, ui: &Ui, placed: &[Placed]) {
    app.sections.shown = placed.iter().map(|p| p.section).collect();
    let Some(s) = app.sections.drag else { return };
    let (down, released, esc) = ui.input(|i| (i.pointer.any_down(), i.pointer.any_released(), i.key_pressed(egui::Key::Escape)));
    if esc || (!down && !released) {
        app.sections.drag = None;
        return;
    }
    let area = ui.clip_rect();
    let target = ui.input(|i| i.pointer.latest_pos()).filter(|p| area.contains(*p)).and_then(|p| {
        let gaps = (0..=placed.len()).filter_map(|i| gap(placed, i).map(|y| (i, y))).filter(|(_, y)| area.y_range().contains(*y));
        let (i, y) = gaps.min_by(|a, b| (a.1 - p.y).abs().total_cmp(&(b.1 - p.y).abs()))?;
        Some((y, moved(&order(app), &app.sections.shown, s, i)?))
    });
    if released {
        app.sections.drag = None;
        if let Some((_, v)) = target {
            app.set_cfg(ORDER_KEY, &write(&v));
        }
        return;
    }
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    if let Some(p) = placed.iter().find(|p| p.section == s) {
        ui.painter().rect_filled(p.rect, 0.0, app.pal.tree_bg.gamma_multiply(0.55));
    }
    if let Some((y, _)) = target {
        ui.painter().hline((area.left() + 4.0)..=(area.right() - 4.0), y.round(), Stroke::new(2.0, app.pal.accent));
    }
    edge_scroll(ui);
}

/// Beim Ziehen am oberen oder unteren Rand läuft der Baum mit.
pub fn edge_scroll(ui: &Ui) {
    let area = ui.clip_rect();
    let y = ui.input(|i| i.pointer.latest_pos()).map_or(area.center().y, |p| p.y);
    let step = if y < area.top() + EDGE { 1.0 } else if y > area.bottom() - EDGE { -1.0 } else { 0.0 };
    if step != 0.0 {
        // Punkte je Sekunde, ohne die Animation von egui (die bremst)
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        ui.scroll_with_delta_animation(egui::vec2(0.0, step * 500.0 * dt), egui::style::ScrollAnimation::none());
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::{Section::*, *};

    #[test]
    fn old_positions_carry_over() {
        assert_eq!(read("", |_| false), ALL.map(|a| a.1), "ab Werk");
        assert_eq!(read(" ", |s| matches!(s, Favorites | RustDesk)), [Personal, RemoteHelp, Team, Favorites, RustDesk]);
        assert_eq!(read("", |_| true), [Team, Favorites, Personal, RustDesk, RemoteHelp]);
    }

    /// Eine eigene Reihenfolge sticht die alten Schalter; Unbekanntes und Doppeltes fällt weg, ein fehlender Abschnitt kommt
    /// hinter seinen Vorgänger.
    #[test]
    fn own_order_wins() {
        assert_eq!(read("Connections,RemoteHelp,Favorites,Personal,RustDesk", |_| true), [Team, RemoteHelp, Favorites, Personal, RustDesk]);
        assert_eq!(read("Connections,Neu,Connections, RustDesk,Favorites", |_| false), [Team, RustDesk, RemoteHelp, Favorites, Personal]);
        for v in [vec![Team, RustDesk, RemoteHelp, Favorites, Personal], ALL.map(|a| a.1).to_vec()] {
            assert_eq!(read(&write(&v), |_| true), v);
        }
    }

    #[test]
    fn move_keeps_hidden_ones() {
        let all = ALL.map(|a| a.1);
        // RustDesk ausgeblendet
        let shown = [Favorites, Personal, RemoteHelp, Team];
        assert_eq!(moved(&all, &shown, RemoteHelp, 0).unwrap(), [RemoteHelp, Favorites, Personal, RustDesk, Team]);
        assert_eq!(moved(&all, &shown, Favorites, 4).unwrap(), [Personal, RustDesk, RemoteHelp, Team, Favorites]);
        assert_eq!(moved(&all, &shown, Favorites, 2).unwrap(), [Personal, RustDesk, Favorites, RemoteHelp, Team]);
        // Die eigene Stelle, ein ausgeblendeter und eine Stelle, die es nicht gibt
        for (s, slot) in [(Personal, 1), (Personal, 2), (RustDesk, 0), (Team, 5)] {
            assert_eq!(moved(&all, &shown, s, slot), None, "{s:?} {slot}");
        }
        assert_eq!(moved(&all, &[Team], Team, 0), None);
        assert_eq!(moved(&all, &[], Team, 0), None);
    }
}
