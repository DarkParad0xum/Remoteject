//! Ausschnitt einer Sitzung (Toolbar > Pfeil neben Screenshot > Ausschnitt): das eingefrorene Bild
//! liegt über dem Tab, darauf ein Rahmen zum Aufziehen, Verschieben und Anpassen. Das
//! Sitzungsfenster darunter schneidet `App::session_cutouts` von selbst aus. Das Bild steht nur im
//! Speicher, bis gespeichert oder kopiert wird; beim Sperren geht der Dialog zu.

use crate::app::{App, DialogView};
use crate::i18n::t;
use crate::icons::Glyph;
use crate::ui_util;
use egui::{pos2, vec2, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle};

/// Kantenlänge der Kacheln: egui nimmt keine Textur über 2048 Pixel
const TILE: usize = 1024;
/// Fangbereich um Kanten und Ecken, in Punkten
const GRIP: f32 = 6.0;
/// Kleiner aufgezogen gilt als Klick, in Bildpixeln
const MIN: i32 = 4;

/// Aufgenommenes Bild, RGBA.
#[derive(Clone)]
pub struct Shot {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Shot {
    /// Teil des Bilds; `a` liegt immer im Bild.
    fn crop(&self, a: Area) -> Shot {
        let (w, h) = ((a.x1 - a.x0) as usize, (a.y1 - a.y0) as usize);
        let mut px = Vec::with_capacity(w * h * 4);
        for y in a.y0 as usize..a.y1 as usize {
            let i = (y * self.w as usize + a.x0 as usize) * 4;
            px.extend_from_slice(&self.px[i..i + w * 4]);
        }
        Shot { w: w as u32, h: h as u32, px }
    }
}

/// Ausschnitt in Bildpixeln, rechts und unten ausschließend.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Area {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl Area {
    fn of(a: (i32, i32), b: (i32, i32)) -> Area {
        Area { x0: a.0.min(b.0), y0: a.1.min(b.1), x1: a.0.max(b.0), y1: a.1.max(b.1) }
    }
}

/// Was am Rahmen angefasst ist.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Grip {
    New,
    Move,
    /// Seiten: links, oben, rechts, unten (zwei davon = Ecke)
    Edge(bool, bool, bool, bool),
}

/// Was an der Stelle `p` zu fassen ist, `tol` Pixel Spielraum.
fn grip_at(a: Option<Area>, p: (i32, i32), tol: i32) -> Grip {
    let Some(a) = a else { return Grip::New };
    let near = |v: i32, e: i32| (v - e).abs() <= tol;
    if p.0 < a.x0 - tol || p.0 > a.x1 + tol || p.1 < a.y0 - tol || p.1 > a.y1 + tol {
        return Grip::New;
    }
    // Bei einem sehr kleinen Rahmen gewinnen rechts und unten: so lässt er sich noch größer ziehen
    let (r, b) = (near(p.0, a.x1), near(p.1, a.y1));
    let (l, o) = (!r && near(p.0, a.x0), !b && near(p.1, a.y0));
    if l || o || r || b {
        Grip::Edge(l, o, r, b)
    } else {
        Grip::Move
    }
}

/// Rahmen nach dem Ziehen von `from` nach `to`, im Bild von `size` gehalten.
fn dragged(base: Option<Area>, grip: Grip, from: (i32, i32), to: (i32, i32), size: (i32, i32)) -> Area {
    let cl = |p: (i32, i32)| (p.0.clamp(0, size.0), p.1.clamp(0, size.1));
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    match (grip, base) {
        (Grip::Move, Some(a)) => {
            let dx = dx.clamp(-a.x0, size.0 - a.x1);
            let dy = dy.clamp(-a.y0, size.1 - a.y1);
            Area { x0: a.x0 + dx, y0: a.y0 + dy, x1: a.x1 + dx, y1: a.y1 + dy }
        }
        (Grip::Edge(l, o, r, b), Some(a)) => {
            let m = |on: bool, d: i32| if on { d } else { 0 };
            // Über die Gegenseite hinaus gezogen dreht sich der Rahmen um
            Area::of(cl((a.x0 + m(l, dx), a.y0 + m(o, dy))), cl((a.x1 + m(r, dx), a.y1 + m(b, dy))))
        }
        _ => Area::of(cl(from), cl(to)),
    }
}

fn cursor(g: Grip) -> CursorIcon {
    match g {
        Grip::New => CursorIcon::Crosshair,
        Grip::Move => CursorIcon::Move,
        Grip::Edge(true, true, ..) | Grip::Edge(_, _, true, true) => CursorIcon::ResizeNwSe,
        Grip::Edge(true, _, _, true) | Grip::Edge(_, true, true, _) => CursorIcon::ResizeNeSw,
        Grip::Edge(l, _, r, _) if l || r => CursorIcon::ResizeHorizontal,
        Grip::Edge(..) => CursorIcon::ResizeVertical,
    }
}

pub struct SnipView {
    /// Sitzung, deren Tab das Bild zeigt; ist er weg oder nicht mehr vorn, geht die Ansicht zu
    session: u64,
    name: String,
    shot: Shot,
    /// Kacheln mit ihrer Lage im Bild, hell und abgedunkelt, erst beim Zeichnen angelegt. Dunkel als
    /// eigenes Bild statt als Schleier darüber: so ändert sich beim Ziehen nur der helle Ausschnitt,
    /// und nur den zeichnet der Renderer neu (`measure_snip`)
    tiles: Vec<(Rect, TextureHandle, TextureHandle)>,
    area: Option<Area>,
    drag: Option<(Grip, (i32, i32), Option<Area>)>,
    /// Hatte im letzten Bild ein Textfeld den Fokus? Bei Enter gibt es ihn schon wieder ab, bevor der
    /// Ausschnitt an der Reihe ist
    typing: bool,
}

/// Zeigt das aufgenommene Bild der Sitzung `session` zum Zuschneiden.
pub fn open(app: &mut App, session: u64, name: String, shot: Shot) {
    app.open_dialog(Box::new(SnipView { session, name, shot, tiles: Vec::new(), area: None, drag: None, typing: false }));
}

/// Foto (`REMOTEJECT_DIALOG=snip`): erfundenes Bild mit fertigem Rahmen über der RDP-Sitzung der Demo.
#[cfg(windows)]
pub fn demo(app: &mut App) {
    app.demo_rdp_resolution();
    let Some(id) = app.active_session() else { return };
    let (w, h) = (1200u32, 860u32);
    let px = (0..w * h)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            let window = (180..820).contains(&x) && (140..600).contains(&y);
            match (window, y < 170, y > h - 40) {
                (_, _, true) => [32, 36, 48, 255],
                (true, true, _) => [60, 90, 150, 255],
                (true, ..) => [244, 245, 248, 255],
                _ => [(20 + x / 12) as u8, (70 + y / 14) as u8, 130, 255],
            }
        })
        .collect();
    let area = Some(Area { x0: 180, y0: 140, x1: 820, y1: 600 });
    app.open_dialog(Box::new(SnipView { session: id, name: "Demo".into(), shot: Shot { w, h, px }, tiles: Vec::new(), area, drag: None, typing: false }));
}

fn dimmed(c: u8) -> u8 {
    (c as u32 * 135 / 255) as u8
}

impl SnipView {
    fn load(&mut self, ctx: &egui::Context) {
        let (w, h) = (self.shot.w as usize, self.shot.h as usize);
        for y in (0..h).step_by(TILE) {
            for x in (0..w).step_by(TILE) {
                let (tw, th) = (TILE.min(w - x), TILE.min(h - y));
                let part = self.shot.crop(Area { x0: x as i32, y0: y as i32, x1: (x + tw) as i32, y1: (y + th) as i32 });
                let dim: Vec<u8> = part.px.chunks_exact(4).flat_map(|p| [dimmed(p[0]), dimmed(p[1]), dimmed(p[2]), 255]).collect();
                let tex = |name: &str, px: &[u8]| ctx.load_texture(format!("snip-{name}-{x}-{y}"), egui::ColorImage::from_rgba_unmultiplied([tw, th], px), egui::TextureOptions::LINEAR);
                self.tiles.push((Rect::from_min_size(pos2(x as f32, y as f32), vec2(tw as f32, th as f32)), tex("hell", &part.px), tex("dunkel", &dim)));
            }
        }
    }
}

/// Andere Dialoge über dem Ausschnitt halten: ein Klick ins Bild holte sonst seine Ebene nach vorn
/// und verdeckte etwa die Rückfrage einer anderen Sitzung. `true`, wenn es welche gibt.
fn others_on_top(ctx: &egui::Context, own: egui::LayerId) -> bool {
    let (others, covered) = ctx.memory(|m| {
        let a = m.areas();
        let others: Vec<egui::LayerId> = a.visible_layer_ids().into_iter().filter(|l| l.order == egui::Order::Middle && *l != own).collect();
        (others, a.top_layer_id(egui::Order::Middle) == Some(own))
    });
    if covered {
        others.iter().for_each(|l| ctx.move_to_top(*l));
    }
    !others.is_empty()
}

impl DialogView for SnipView {
    fn is_snip(&self) -> bool {
        true
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let Some(tab) = app.tab_rect.filter(|_| app.active_session() == Some(self.session)) else { return false };
        if self.tiles.is_empty() {
            self.load(ctx);
        }
        let pal = app.pal;
        let ppp = ctx.pixels_per_point();
        let size = vec2(self.shot.w as f32, self.shot.h as f32);
        // Bildpixel auf Bildschirmpixel; nur ein größeres Bild (Sitzung im eigenen Fenster) wird kleiner
        let k = (tab.width() * ppp / size.x).min(tab.height() * ppp / size.y).min(1.0);
        let k = if k > 0.995 { 1.0 } else { k } / ppp;
        let snap = |p: Pos2| pos2((p.x * ppp).round() / ppp, (p.y * ppp).round() / ppp);
        let origin = snap(tab.min + ((tab.size() - size * k) / 2.0).max(vec2(0.0, 0.0)));
        let on_screen = |r: Rect| Rect::from_min_max(origin + r.min.to_vec2() * k, origin + r.max.to_vec2() * k);
        let of_area = |a: Area| on_screen(Rect::from_min_max(pos2(a.x0 as f32, a.y0 as f32), pos2(a.x1 as f32, a.y1 as f32)));
        let to_px = |p: Pos2| (((p.x - origin.x) / k).round() as i32, ((p.y - origin.y) / k).round() as i32);
        let limit = (self.shot.w as i32, self.shot.h as i32);

        let (mut copy, mut save, mut close) = (false, false, false);
        let shown = egui::Area::new(egui::Id::unique("snip")).order(egui::Order::Middle).fixed_pos(tab.min).constrain(false).show(ctx, |ui| {
            ui.set_clip_rect(tab);
            let (_, resp) = ui.allocate_exact_size(tab.size(), Sense::drag());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, t("Ausschnitt der Sitzung", "Section of the session")));
            let p = ui.painter().clone();
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            p.rect_filled(tab, 0.0, Color32::from_gray(13));
            for (r, _, dim) in &self.tiles {
                p.image(dim.id(), on_screen(*r), uv, Color32::WHITE);
            }

            let tol = (GRIP / k) as i32;
            if resp.drag_started_by(egui::PointerButton::Primary) {
                if let Some(at) = ui.input(|i| i.pointer.press_origin()).map(to_px) {
                    self.drag = Some((grip_at(self.area, at, tol), at, self.area));
                }
            }
            if let (Some((grip, from, base)), Some(at)) = (self.drag, resp.interact_pointer_pos().map(to_px)) {
                let a = dragged(base, grip, from, at, limit);
                self.area = (a.x1 - a.x0 >= MIN && a.y1 - a.y0 >= MIN).then_some(a);
            }
            if resp.drag_stopped() || !ui.input(|i| i.pointer.any_down()) {
                self.drag = None;
            }
            let hover = self.drag.map(|d| d.0).or_else(|| resp.hover_pos().map(|q| grip_at(self.area, to_px(q), tol)));
            if let Some(g) = hover {
                ui.ctx().set_cursor_icon(cursor(g));
            }

            let Some(a) = self.area else {
                let text = t("Ausschnitt mit der Maus aufziehen, Esc bricht ab", "Drag the mouse to select a section, Esc cancels");
                label(&p, ui, pos2(tab.center().x, tab.top() + 24.0), egui::Align2::CENTER_CENTER, text);
                return;
            };
            let r = of_area(a);
            let bright = p.with_clip_rect(r.intersect(tab));
            for (tr, tex, _) in self.tiles.iter().filter(|(tr, ..)| on_screen(*tr).intersects(r)) {
                bright.image(tex.id(), on_screen(*tr), uv, Color32::WHITE);
            }
            p.rect_stroke(r, 0.0, Stroke::new(1.0, pal.select), StrokeKind::Outside);
            for x in [r.left(), r.center().x, r.right()] {
                for y in [r.top(), r.center().y, r.bottom()] {
                    if (x, y) != (r.center().x, r.center().y) {
                        p.rect(Rect::from_center_size(pos2(x, y), vec2(6.0, 6.0)), 0.0, Color32::WHITE, Stroke::new(1.0, pal.select), StrokeKind::Inside);
                    }
                }
            }
            let above = r.top() - 12.0 > tab.top() + 8.0;
            let at = pos2(r.left().max(tab.left()), if above { r.top() - 6.0 } else { r.top() + 6.0 });
            label(&p, ui, at, if above { egui::Align2::LEFT_BOTTOM } else { egui::Align2::LEFT_TOP }, &format!("{} x {}", a.x1 - a.x0, a.y1 - a.y0));
            if self.drag.is_some() {
                return;
            }
            let bar = bar_rect(r, tab);
            // Erst die Fläche, damit ein Klick zwischen die Knöpfe keinen neuen Rahmen anfängt
            ui.interact(bar, ui.scope_id().with("snip_bar"), Sense::click_and_drag());
            p.rect(bar, 3.0, pal.panel, Stroke::new(1.0, pal.border), StrokeKind::Inside);
            ui.scope_builder(egui::UiBuilder::new().max_rect(bar.shrink(4.0)).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
                copy = ui_util::icon_button(ui, Glyph::Copy, t("Kopieren", "Copy"), true).clicked();
                save = ui_util::icon_button(ui, Glyph::Save, t("Speichern", "Save"), true).clicked();
                close = ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), true).clicked();
            });
        });
        // Tasten nur, wenn sie hierher gehören: nicht bei einem anderen Dialog oder im Suchfeld
        let typing = ctx.egui_wants_keyboard_input();
        let other = others_on_top(ctx, shown.response.layer_id) || !app.new_dialogs.is_empty() || typing || self.typing;
        self.typing = typing;
        if !other {
            ctx.input_mut(|i| {
                close |= i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
                save |= i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                copy |= i.events.iter().any(|e| matches!(e, egui::Event::Copy)) || i.consume_key(egui::Modifiers::CTRL, egui::Key::C);
            });
        }
        if let Some(a) = self.area.filter(|_| !close && (copy || save)) {
            let part = self.shot.crop(a);
            // Scheitert es, bleibt das Bild für einen zweiten Versuch stehen
            close = if copy { app.copy_shot(&part) } else { app.save_shot(&self.name, &part) };
        }
        if close {
            // Weiter in der Sitzung tippen, wo man war
            app.sessions.request_focus(self.session);
        }
        !close
    }
}

/// Platz für die Knöpfe: unter dem Rahmen, sonst darüber, sonst unten darin.
fn bar_rect(r: Rect, tab: Rect) -> Rect {
    let size = vec2(3.0 * 92.0 + 8.0, 32.0);
    let x = (r.right() - size.x).clamp(tab.left(), (tab.right() - size.x).max(tab.left()));
    let y = if r.bottom() + 8.0 + size.y <= tab.bottom() {
        r.bottom() + 8.0
    } else if r.top() - 8.0 - size.y >= tab.top() {
        r.top() - 8.0 - size.y
    } else {
        r.bottom().min(tab.bottom()) - 8.0 - size.y
    };
    Rect::from_min_size(pos2(x, y), size)
}

/// Weißer Text auf dunklem Grund, überall auf dem Bild lesbar.
fn label(p: &egui::Painter, ui: &egui::Ui, at: Pos2, align: egui::Align2, text: &str) {
    let g = p.layout_no_wrap(text.to_string(), egui::TextStyle::Body.resolve(ui.style()), Color32::WHITE);
    let r = align.anchor_size(at, g.size() + vec2(10.0, 4.0));
    p.rect_filled(r, 2.0, Color32::from_black_alpha(190));
    p.galley(r.min + vec2(5.0, 2.0), g, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: (i32, i32) = (100, 80);

    fn a(x0: i32, y0: i32, x1: i32, y1: i32) -> Area {
        Area { x0, y0, x1, y1 }
    }

    #[test]
    fn grips() {
        let s = Some(a(20, 20, 60, 50));
        assert_eq!(grip_at(None, (5, 5), 3), Grip::New);
        assert_eq!(grip_at(s, (5, 5), 3), Grip::New);
        assert_eq!(grip_at(s, (40, 35), 3), Grip::Move);
        assert_eq!(grip_at(s, (18, 22), 3), Grip::Edge(true, true, false, false));
        assert_eq!(grip_at(s, (61, 35), 3), Grip::Edge(false, false, true, false));
        assert_eq!(grip_at(Some(a(20, 20, 24, 24)), (22, 22), 3), Grip::Edge(false, false, true, true), "winzig: größer ziehen");
    }

    /// Aufziehen in jede Richtung, Verschieben und Anpassen bleiben im Bild.
    #[test]
    fn dragging_stays_inside() {
        assert_eq!(dragged(None, Grip::New, (50, 40), (10, 200), S), a(10, 40, 50, 80));
        let s = Some(a(20, 20, 60, 50));
        assert_eq!(dragged(s, Grip::Move, (30, 30), (500, -500), S), a(60, 0, 100, 30));
        assert_eq!(dragged(s, Grip::Edge(true, false, false, false), (20, 30), (-9, 30), S), a(0, 20, 60, 50));
        assert_eq!(dragged(s, Grip::Edge(false, false, true, true), (60, 50), (10, 70), S), a(10, 20, 20, 70), "über die Gegenseite");
    }

    /// Am echten Fensteraufbau: aufziehen, verschieben, Enter speichert genau den Ausschnitt; Esc
    /// speichert nichts; ein anderer Tab vorn schließt die Ansicht.
    #[test]
    fn select_and_save() {
        use egui::{Event, Key, Modifiers, PointerButton};
        let (_g, mut app) = crate::testutil::demo_app("snip", None);
        let dir = std::env::temp_dir().join(format!("rdpm-snip-{}", std::process::id()));
        app.set_cfg("ScreenshotPath", &dir.display().to_string());
        let frame = |app: &mut App, events: Vec<Event>| {
            let ctx = app.ctx.clone();
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1500.0, 1000.0))), events, ..Default::default() };
            ctx.run_ui(raw, |ui| {
                crate::mainui::ui(app, ui);
                app.run_dialogs(ui.ctx());
            })
            .textures_delta
            .clear();
        };
        let area = |app: &mut App| app.dialogs.iter_mut().filter_map(|d| d.as_any()?.downcast_mut::<SnipView>()).next().map(|v| v.area);
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let drag = |app: &mut App, from: Pos2, to: Pos2| {
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            frame(app, vec![Event::PointerMoved(from)]);
            frame(app, vec![button(from, true)]);
            frame(app, vec![Event::PointerMoved(from + (to - from) / 2.0)]);
            frame(app, vec![Event::PointerMoved(to)]);
            frame(app, vec![button(to, false)]);
            frame(app, Vec::new());
        };
        demo(&mut app);
        for _ in 0..4 {
            frame(&mut app, Vec::new());
        }
        let tab = app.tab_rect.expect("Tab");
        let c = tab.center();
        // Das Bild (1200x860) steht in der Mitte, seine Mitte auf der des Tabs
        let view = |app: &mut App| area(app).expect("offen").expect("Rahmen");
        app.dialogs.iter_mut().filter_map(|d| d.as_any()?.downcast_mut::<SnipView>()).for_each(|v| v.area = None);
        drag(&mut app, c - vec2(100.0, 50.0), c + vec2(20.0, 30.0));
        let a = view(&mut app);
        assert_eq!((a.x1 - a.x0, a.y1 - a.y0), (120, 80));
        drag(&mut app, c - vec2(40.0, 10.0), c - vec2(70.0, 15.0));
        let b = view(&mut app);
        assert_eq!((b.x0, b.y0, b.x1 - b.x0, b.y1 - b.y0), (a.x0 - 30, a.y0 - 5, 120, 80), "verschoben");
        frame(&mut app, vec![key(Key::Enter)]);
        frame(&mut app, Vec::new());
        assert!(area(&mut app).is_none(), "zu nach dem Speichern");
        let saved: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(saved.len(), 1, "{saved:?}");
        let img = image::open(&saved[0]).unwrap();
        assert_eq!((img.width(), img.height()), (120, 80));
        // Bei einem anderen Dialog oder im Suchfeld gelten die Tasten nicht dem Ausschnitt
        demo(&mut app);
        frame(&mut app, Vec::new());
        app.info("Hinweis", "Text");
        frame(&mut app, Vec::new());
        frame(&mut app, Vec::new());
        frame(&mut app, vec![key(Key::Enter)]);
        assert!(area(&mut app).is_some(), "Enter galt dem Hinweis");
        app.dialogs.retain(|d| d.is_snip());
        for _ in 0..3 {
            frame(&mut app, Vec::new());
        }
        app.ctx.memory_mut(|m| m.request_focus(egui::Id::new("search_box")));
        frame(&mut app, Vec::new());
        frame(&mut app, vec![key(Key::Enter)]);
        assert!(area(&mut app).is_some(), "Enter galt dem Suchfeld");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // Ein neuer Screenshot macht den Ausschnitt zu, statt ihn mit aufzunehmen
        app.take_session_screenshot();
        assert!(area(&mut app).is_none());
        // Geht das Speichern nicht, bleibt das Bild stehen
        demo(&mut app);
        frame(&mut app, Vec::new());
        std::fs::write(dir.join("datei"), b"x").unwrap();
        app.set_cfg("ScreenshotPath", &dir.join("datei").display().to_string());
        app.ctx.memory_mut(|m| m.surrender_focus(egui::Id::new("search_box")));
        frame(&mut app, Vec::new());
        frame(&mut app, vec![key(Key::Enter)]);
        assert!(area(&mut app).is_some() && app.dialogs.len() + app.new_dialogs.len() >= 2, "Fehler gezeigt, Bild noch da");
        app.dialogs.clear();
        app.new_dialogs.clear();
        let _ = std::fs::remove_file(dir.join("datei"));
        app.set_cfg("ScreenshotPath", &dir.display().to_string());
        frame(&mut app, Vec::new());
        // Esc, dann ein anderer Tab
        demo(&mut app);
        frame(&mut app, Vec::new());
        frame(&mut app, vec![key(Key::Escape)]);
        assert!(area(&mut app).is_none());
        demo(&mut app);
        frame(&mut app, Vec::new());
        assert!(area(&mut app).is_some());
        crate::tabs::audit::open(&mut app);
        frame(&mut app, Vec::new());
        assert!(area(&mut app).is_none(), "anderer Tab vorn");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Wie lange ein Bild beim Ziehen des Rahmens braucht, auf einem großen Bildschirm:
    /// `cargo test --release measure_snip -- --ignored --nocapture`
    #[test]
    #[ignore = "Messung, von Hand starten"]
    fn measure_snip() {
        use frameject::render::{Frame, Renderer};
        let (_g, mut app) = crate::testutil::demo_app("snip-measure", None);
        demo(&mut app);
        app.dialogs.clear();
        app.new_dialogs.clear();
        let id = app.active_session().unwrap();
        let (w, h) = (2300u32, 1330u32);
        let px = (0..w * h).flat_map(|i| [(i % 251) as u8, (i / w % 253) as u8, (i % 17 * 9) as u8, 255]).collect();
        open(&mut app, id, "M".into(), Shot { w, h, px });
        let (mut renderer, mut frame) = (Renderer::new(), Frame::new(2560, 1440));
        let mut total = std::time::Duration::ZERO;
        for i in 0..40 {
            app.dialogs.iter_mut().filter_map(|d| d.as_any()?.downcast_mut::<SnipView>()).for_each(|v| v.area = Some(a(200, 150, 800 + i * 20, 500 + i * 12)));
            let start = std::time::Instant::now();
            let ctx = app.ctx.clone();
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(2560.0, 1440.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                crate::mainui::ui(&mut app, ui);
                app.run_dialogs(ui.ctx());
            });
            let delta = std::mem::take(&mut out.textures_delta);
            renderer.render(&mut frame, &ctx.tessellate(out.shapes, 1.0), &delta, 1.0);
            if i >= 10 {
                total += start.elapsed();
            }
        }
        println!("je Bild {:.1} ms", total.as_secs_f64() * 1000.0 / 30.0);
    }

    #[test]
    fn screenshots_never_overwrite() {
        let dir = std::env::temp_dir().join(format!("rdpm-snip-name-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let free = || crate::defaults::free_path(&dir, "A", "png");
        assert_eq!(free(), dir.join("A.png"));
        std::fs::write(free(), b"x").unwrap();
        assert_eq!(free(), dir.join("A (2).png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crop_takes_the_right_pixels() {
        let px: Vec<u8> = (0..4 * 3).flat_map(|i| [i as u8, 0, 0, 255]).collect();
        let c = Shot { w: 4, h: 3, px }.crop(a(1, 1, 3, 3));
        assert_eq!((c.w, c.h), (2, 2));
        assert_eq!(c.px.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [5, 6, 9, 10]);
    }

    #[test]
    fn bar_is_always_visible() {
        let tab = Rect::from_min_max(pos2(200.0, 100.0), pos2(1000.0, 700.0));
        for r in [(300.0, 200.0, 600.0, 400.0), (210.0, 300.0, 230.0, 699.0), (200.0, 100.0, 1000.0, 700.0), (990.0, 101.0, 999.0, 110.0)] {
            let b = bar_rect(Rect::from_min_max(pos2(r.0, r.1), pos2(r.2, r.3)), tab);
            assert!(tab.contains_rect(b), "{r:?}: {b:?}");
        }
    }
}
