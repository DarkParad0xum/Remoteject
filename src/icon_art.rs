//! Symbole des Programms (Systemicons, Menüs, Toolbar, Knöpfe) als flache Flächen: im 16er-Raster beschrieben, einmal
//! je Pixelgröße geglättet gerechnet und als Textur gemerkt. Die Zeichenbefehle von egui können
//! keine nicht konvexen Flächen (Kontinente der Weltkugel) und wären bei 18 Pixeln unscharf.

use crate::icons::Glyph;
use egui::{Color32, ColorImage, Painter, Rect, TextureHandle};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

type P = (f32, f32);

enum Shape {
    /// Fläche aus geschlossenen Linienzügen
    Fill(Vec<Vec<P>>, Color32),
    /// Linienzug mit runden Enden, Breite
    Line(Vec<P>, f32, Color32),
    /// Fläche wegnehmen (Loch oder Lücke um etwas Davorliegendes)
    Cut(Vec<P>),
}

const BLUE: u32 = 0x4a90e2;
const DBLUE: u32 = 0x2f6db5;
const GREEN: u32 = 0x34a853;
const RED: u32 = 0xe5484d;
const YELLOW: u32 = 0xffc943;
const ORANGE: u32 = 0xf07f2e;
const STEEL: u32 = 0x7a8699;
const DARK: u32 = 0x2b3340;
/// Leuchte an Servern und Laufwerken
const LAMP: u32 = 0x8cf0a0;
/// Papier und Fenster, deren Rand und die Zeilen darauf
const PAPER: u32 = 0xf2f4f7;
const BORDER: u32 = 0x9aa5b4;
const LINES: u32 = 0x8fa3bd;
/// Bildschirm: Gehäuse und Bild
const SCREEN: [u32; 2] = [DBLUE, 0x7fb8f5];

/// Teiler je Pixel und Richtung beim Glätten
const SUB: usize = 6;

fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn circle((x, y): P, r: f32) -> Vec<P> {
    (0..=40).map(|i| (i as f32 / 40.0 * std::f32::consts::TAU).sin_cos()).map(|(s, c)| (x + r * c, y + r * s)).collect()
}

/// Rechteck mit runden Ecken, geschlossen (letzter Punkt = erster).
fn round_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Vec<P> {
    let mut v = Vec::new();
    for (cx, cy, from) in [(x + w - r, y + r, -90.0f32), (x + w - r, y + h - r, 0.0), (x + r, y + h - r, 90.0), (x + r, y + r, 180.0)] {
        for i in 0..=8 {
            let (s, c) = (from + i as f32 * 11.25).to_radians().sin_cos();
            v.push((cx + r * c, cy + r * s));
        }
    }
    v.push(v[0]);
    v
}

/// Pfad in SVG-Schreibweise, nur M, L, C, c und Z.
fn path(d: &str) -> Vec<Vec<P>> {
    let mut out: Vec<Vec<P>> = Vec::new();
    let mut nums: Vec<f32> = Vec::new();
    let mut cmd = ' ';
    let mut flush = |cmd: char, nums: &mut Vec<f32>| {
        let pts: Vec<P> = nums.chunks_exact(2).map(|c| (c[0], c[1])).collect();
        nums.clear();
        match cmd {
            'M' => out.push(pts),
            'L' => out.last_mut().expect("M zuerst").extend(pts),
            'C' | 'c' => {
                let line = out.last_mut().expect("M zuerst");
                for k in pts.chunks_exact(3) {
                    let a = *line.last().expect("Punkt");
                    let abs = |p: P| if cmd == 'c' { (a.0 + p.0, a.1 + p.1) } else { p };
                    let (b, c, d) = (abs(k[0]), abs(k[1]), abs(k[2]));
                    for i in 1..=10 {
                        let t = i as f32 / 10.0;
                        let u = 1.0 - t;
                        let f = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
                        line.push((f(a.0, b.0, c.0, d.0), f(a.1, b.1, c.1, d.1)));
                    }
                }
            }
            _ => {}
        }
    };
    let mut num = String::new();
    for ch in d.chars().chain(std::iter::once(' ')) {
        let goes_on = ch.is_ascii_digit() || (ch == '.' && !num.contains('.')) || (ch == '-' && num.is_empty());
        if goes_on {
            num.push(ch);
            continue;
        }
        if !num.is_empty() {
            nums.push(num.parse().unwrap_or(0.0));
            num.clear();
        }
        if ch == '-' || ch == '.' {
            num.push(ch);
        } else if ch.is_ascii_alphabetic() {
            flush(cmd, &mut nums);
            cmd = ch;
        }
    }
    flush(cmd, &mut nums);
    out
}

const LAND: &str = "M2.1 5.2C3 3.2 4.8 1.9 7 1.6c.8 .5 .4 1.3 -.5 1.7 -.1 1.2 -1.4 1.3 -1.8 2.3 -.4 1 -1.2 1 -1.5 1.9 -.6 .2 -1.2 -.3 -1.5 -.8 0 -.5 .2 -1 .4 -1.5Z\
M4.2 8.7c1.2 0 2.3 .6 2.4 1.6 -.1 1.2 -1 1.7 -1.4 2.9 -.3 .2 -.6 0 -.8 -.2 -.8 -1.3 -1.1 -2.9 -.2 -4.3Z\
M9.3 3c.9 -.9 2 -1.1 3 -.7 1 .9 1.7 2 2 3.3 -.6 .5 -1.4 0 -2.1 -.2 -.2 .6 .7 .9 1 1.5 -.1 1.7 -1.1 2.6 -1.4 4.1 -.4 .8 -1.1 .7 -1.3 -.1 -.2 -1.1 0 -2 -.5 -2.9 -1.1 -.2 -1.7 -1.1 -1.5 -2.2 .2 -.8 .6 -1.2 1 -1.6 -.3 -.3 -.4 -.8 -.2 -1.2Z";

/// Weltkugel um `at` mit Radius `r`.
fn globe(v: &mut Vec<Shape>, at: P, r: f32) {
    let k = r / 6.7;
    let land = path(LAND).into_iter().map(|l| l.into_iter().map(|(x, y)| (at.0 + (x - 8.0) * k, at.1 + (y - 7.8) * k)).collect()).collect();
    v.push(Shape::Fill(vec![circle(at, r)], rgb(0x3a82d2)));
    v.push(Shape::Fill(land, rgb(0xe9eff6)));
    // Feiner Rand, sonst fransen die hellen Kontinente auf weißem Grund aus
    v.push(Shape::Line(circle(at, r - 0.35), 0.7, rgb(0x2a66ae)));
}

/// Zwei Einschübe übereinander, `lamp` in Grün oder Weiß.
fn server(v: &mut Vec<Shape>, x: f32, y: f32, w: f32, h: f32, gap: f32, lamp: Color32, slot: bool) {
    for (i, c) in [0x4a90e2, 0x2f6db5].into_iter().enumerate() {
        let top = y + i as f32 * (h + gap);
        let mid = top + h / 2.0;
        v.push(Shape::Fill(vec![round_rect(x, top, w, h, 1.4)], rgb(c)));
        v.push(Shape::Fill(vec![circle((x + w * 0.21, mid), h * 0.19)], lamp));
        if slot {
            v.push(Shape::Line(vec![(x + w * 0.46, mid), (x + w * 0.81, mid)], 1.2, Color32::WHITE));
        }
    }
}

/// Runder Grund der Zeichen für OK, Abbrechen, Info und so weiter.
fn disc(v: &mut Vec<Shape>, col: u32) {
    v.push(Shape::Fill(vec![circle((8.0, 8.0), 6.8)], rgb(col)));
}

/// Fenster mit farbiger Titelleiste.
fn window(v: &mut Vec<Shape>, title: Color32) {
    let frame = round_rect(1.0, 2.0, 14.0, 12.0, 1.8);
    v.push(Shape::Fill(vec![frame.clone()], rgb(PAPER)));
    v.push(Shape::Line(frame, 0.8, rgb(BORDER)));
    v.push(Shape::Fill(path("M0.6 5.6L0.6 3.8C.6 2.6 1.6 1.6 2.8 1.6L13.2 1.6C14.4 1.6 15.4 2.6 15.4 3.8L15.4 5.6Z"), title));
}

/// Blatt mit umgeknickter Ecke, `at` oben links.
fn page(v: &mut Vec<Shape>, at: P, size: P) {
    let (x, y, r, b, f) = (at.0, at.1, at.0 + size.0, at.1 + size.1, 3.2);
    let sheet = vec![(x, y), (r - f, y), (r, y + f), (r, b), (x, b), (x, y)];
    v.push(Shape::Line(sheet.clone(), 1.0, rgb(BORDER)));
    v.push(Shape::Fill(vec![sheet], rgb(PAPER)));
    v.push(Shape::Fill(vec![vec![(r - f, y - 0.3), (r + 0.3, y + f), (r - f, y + f)]], rgb(BORDER)));
}

/// Bildschirm auf Fuß, `case` Gehäuse und Bild.
fn monitor(v: &mut Vec<Shape>, at: P, size: P, foot: Color32, case: [u32; 2]) {
    let (m, b) = (at.0 + size.0 / 2.0, at.1 + size.1);
    v.push(Shape::Line(vec![(m, b - 0.5), (m, b + 1.9)], 2.0, rgb(0x64748b)));
    v.push(Shape::Line(vec![(m - 2.5, b + 2.5), (m + 2.5, b + 2.5)], 1.5, foot));
    v.push(Shape::Fill(vec![round_rect(at.0, at.1, size.0, size.1, 1.6)], rgb(case[0])));
    v.push(Shape::Fill(vec![round_rect(at.0 + 1.2, at.1 + 1.2, size.0 - 2.4, size.1 - 2.4, 0.6)], rgb(case[1])));
}

/// Person, `top` Mitte der Kopfoberkante, `k` Größe (1 = ganze Höhe).
fn person(v: &mut Vec<Shape>, top: P, k: f32, shirt: Color32) {
    let at = |(x, y): P| (top.0 + x * k, top.1 + y * k);
    let body = path("M-5.8 13C-5.8 9.2 -3.4 7.2 0 7.2C3.4 7.2 5.8 9.2 5.8 13Z").into_iter().map(|l| l.into_iter().map(at).collect()).collect();
    v.push(Shape::Fill(body, shirt));
    v.push(Shape::Fill(vec![circle(at((0.0, 3.0)), 3.0 * k)], rgb(0xf0b98d)));
}

fn shapes(g: Glyph, dark: bool) -> Option<Vec<Shape>> {
    use Shape::{Cut, Fill, Line};
    let mut v = Vec::new();
    // Auf dunklem Grund (auch dunkle Titelleisten) heller, sonst geht Grau darin unter
    let steel = rgb(if dark { 0xa9b4c3 } else { STEEL });
    match g {
        Glyph::Folder | Glyph::Network | Glyph::FolderRgb(..) => {
            let (body, tab, edge) = match g {
                Glyph::FolderRgb(r, gr, b) => {
                    let (body, tab, edge) = crate::icons::folder_shades(Color32::from_rgb(r, gr, b), dark);
                    let luma = 0.299 * r as f32 + 0.587 * gr as f32 + 0.114 * b as f32;
                    // Sehr dunkle und sehr helle Ordner verschwänden sonst im Hintergrund
                    (body, tab, (!(76.0..=215.0).contains(&luma)).then_some(edge))
                }
                _ => (rgb(0xffc943), rgb(0xd9961a), None),
            };
            let back = path("M1.5 12.5L1.5 3.5C1.5 2.9 1.9 2.5 2.5 2.5L5.9 2.5L7.5 4.2L13.5 4.2C14.1 4.2 14.5 4.6 14.5 5.2L14.5 8L14.5 12.5Z");
            let front = round_rect(1.5, 5.7, 13.0, 8.0, 1.2);
            if let Some(e) = edge {
                v.push(Line(back[0].clone(), 1.0, e));
            }
            v.push(Fill(back, tab));
            v.push(Fill(vec![front.clone()], body));
            if let Some(e) = edge {
                v.push(Line(front, 0.8, e));
            }
            if g == Glyph::Network {
                v.push(Cut(round_rect(6.6, 6.9, 9.4, 10.0, 1.5)));
                v.push(Line(vec![(9.6, 14.6), (13.0, 14.6)], 1.2, steel));
                v.push(Line(vec![(11.3, 12.6), (11.3, 14.4)], 1.4, steel));
                v.push(Fill(vec![round_rect(7.5, 7.8, 7.6, 5.2, 0.9)], rgb(BLUE)));
            }
        }
        Glyph::Tower => server(&mut v, 1.5, 2.0, 13.0, 5.4, 1.2, rgb(0x8cf0a0), true),
        Glyph::TowerNet => {
            server(&mut v, 1.0, 1.3, 11.0, 4.5, 1.0, Color32::WHITE, false);
            v.push(Cut(circle((10.8, 10.8), 5.2)));
            globe(&mut v, (10.8, 10.8), 4.5);
        }
        Glyph::Terminal => {
            v.push(Fill(vec![round_rect(1.0, 2.0, 14.0, 12.0, 2.0)], rgb(0x2b3340)));
            v.push(Line(round_rect(1.0, 2.0, 14.0, 12.0, 2.0), 0.8, rgb(0x6b7789)));
            v.push(Line(vec![(4.0, 5.5), (6.6, 8.0), (4.0, 10.5)], 1.5, rgb(0x5fe08a)));
            v.push(Line(vec![(8.3, 10.8), (11.9, 10.8)], 1.4, Color32::WHITE));
        }
        Glyph::Eye => {
            v.push(Line(vec![(8.0, 11.0), (8.0, 13.4)], 2.0, rgb(0x6b47bf)));
            v.push(Line(vec![(5.5, 14.0), (10.5, 14.0)], 1.5, rgb(0x8b63e6)));
            v.push(Fill(vec![round_rect(1.0, 2.0, 14.0, 9.5, 1.6)], rgb(0x8b63e6)));
            v.push(Fill(path("M6.3 3.8L10.9 6.9L8.8 7.3L7.8 9.2Z"), Color32::WHITE));
        }
        Glyph::Globe => globe(&mut v, (8.0, 8.0), 6.7),
        Glyph::AppWindow => {
            window(&mut v, rgb(ORANGE));
            v.push(Line(vec![(5.0, 9.8), (10.4, 9.8)], 1.4, rgb(0xf07f2e)));
            v.push(Line(vec![(8.2, 7.5), (10.6, 9.8), (8.2, 12.1)], 1.4, rgb(0xf07f2e)));
        }
        Glyph::Search => {
            v.push(Line(vec![(10.3, 10.3), (14.0, 14.0)], 2.4, steel));
            v.push(Fill(vec![circle((6.7, 6.7), 4.6)], rgb(0xd8f3df)));
            v.push(Line(circle((6.7, 6.7), 4.6), 1.8, rgb(0x34a853)));
        }
        Glyph::Monitor => {
            monitor(&mut v, (1.0, 2.0), (14.0, 9.5), steel, SCREEN);
        }
        Glyph::MonitorReady => {
            monitor(&mut v, (1.0, 2.0), (14.0, 9.5), steel, [0x1e8e3e, 0x7be495]);
        }
        Glyph::Language => {
            v.push(Fill(vec![round_rect(0.8, 0.8, 9.6, 9.6, 1.6)], rgb(BLUE)));
            v.push(Line(vec![(2.9, 7.9), (5.1, 2.9), (7.3, 7.9)], 1.2, Color32::WHITE));
            v.push(Line(vec![(3.8, 6.2), (6.4, 6.2)], 1.1, Color32::WHITE));
            v.push(Cut(round_rect(5.4, 5.4, 11.0, 11.0, 2.2)));
            v.push(Fill(vec![round_rect(6.2, 6.2, 9.2, 9.2, 1.6)], rgb(DBLUE)));
            v.push(Line(vec![(10.8, 7.5), (10.8, 8.8)], 1.1, Color32::WHITE));
            v.push(Line(vec![(8.2, 9.2), (13.4, 9.2)], 1.1, Color32::WHITE));
            v.push(Line(path("M12.4 9.4C11.8 11.6 10.4 13 8.4 13.8").remove(0), 1.1, Color32::WHITE));
            v.push(Line(path("M9.2 9.4C9.8 11.6 11.2 13 13.2 13.8").remove(0), 1.1, Color32::WHITE));
        }
        Glyph::Server => {
            for (i, y) in [1.3f32, 5.9, 10.5].into_iter().enumerate() {
                v.push(Fill(vec![round_rect(2.0, y, 12.0, 4.0, 1.1)], rgb(match (dark, i == 1) { (false, true) => 0x64748b, (false, false) => STEEL, (true, true) => 0x8492a6, (true, false) => 0x98a5b7 })));
                v.push(Fill(vec![circle((4.4, y + 2.0), 0.9)], rgb(LAMP)));
                v.push(Line(vec![(7.4, y + 2.0), (11.6, y + 2.0)], 1.0, Color32::WHITE));
            }
        }
        Glyph::Overview => {
            window(&mut v, rgb(BLUE));
            for (x, top, col) in [(3.4, 9.6, GREEN), (6.9, 7.4, ORANGE), (10.4, 8.6, RED)] {
                v.push(Fill(vec![round_rect(x, top, 2.2, 12.6 - top, 0.5)], rgb(col)));
            }
        }
        Glyph::Star => {
            let star: Vec<P> = (0..=10)
                .map(|i| {
                    let (s, c) = (i as f32 * std::f32::consts::PI / 5.0 - std::f32::consts::FRAC_PI_2).sin_cos();
                    let r = if i % 2 == 0 { 6.6 } else { 3.1 };
                    (8.0 + r * c, 8.6 + r * s)
                })
                .collect();
            v.push(Line(star.clone(), 1.6, rgb(0xe9a71e)));
            v.push(Fill(vec![star], rgb(YELLOW)));
        }
        Glyph::RemoteHelp => {
            monitor(&mut v, (1.0, 4.2), (12.4, 7.9), steel, SCREEN);
            v.push(Cut(round_rect(6.2, 0.4, 9.6, 8.4, 2.2)));
            v.push(Fill(vec![round_rect(7.2, 1.2, 8.0, 5.6, 1.6)], rgb(ORANGE)));
            v.push(Fill(vec![vec![(8.6, 6.2), (11.6, 6.2), (8.8, 8.8)]], rgb(ORANGE)));
            v.push(Line(vec![(9.0, 3.1), (13.4, 3.1)], 1.0, Color32::WHITE));
            v.push(Line(vec![(9.0, 5.0), (12.0, 5.0)], 1.0, Color32::WHITE));
        }
        Glyph::RustDesk => {
            v.push(Line(path("M2.9 9.4L2.9 8C2.9 0.6 13.1 0.6 13.1 8L13.1 9.4").remove(0), 1.5, steel));
            v.push(Line(path("M13 11C13 13.6 11.4 14.1 9 14.1").remove(0), 1.2, steel));
            v.push(Fill(vec![round_rect(1.2, 7.6, 3.9, 5.4, 1.5)], rgb(ORANGE)));
            v.push(Fill(vec![round_rect(10.9, 7.6, 3.9, 5.4, 1.5)], rgb(ORANGE)));
            v.push(Fill(vec![circle((8.3, 14.1), 1.3)], rgb(ORANGE)));
        }
        Glyph::Lock => {
            v.push(Line(path("M4.9 8L4.9 5.2C4.9 1.2 11.1 1.2 11.1 5.2L11.1 8").remove(0), 1.8, steel));
            v.push(Fill(vec![round_rect(2.8, 6.8, 10.4, 7.8, 1.6)], rgb(0xffb92e)));
            v.push(Fill(vec![circle((8.0, 10.0), 1.3)], rgb(0x7a4f00)));
            v.push(Line(vec![(8.0, 10.2), (8.0, 12.1)], 1.1, rgb(0x7a4f00)));
        }
        Glyph::Connect | Glyph::Disconnect => {
            let d = if g == Glyph::Connect { 0.0 } else { 1.0 };
            v.push(Line(vec![(2.0, 14.0), (5.0 - d, 11.0 + d)], 1.7, steel));
            v.push(Line(vec![(14.0, 2.0), (11.0 + d, 5.0 - d)], 1.7, steel));
            if g == Glyph::Disconnect {
                v.push(Line(vec![(5.4, 7.6), (7.0, 6.0)], 1.3, steel));
                v.push(Line(vec![(7.9, 10.1), (9.5, 8.5)], 1.3, steel));
            }
            v.push(Fill(vec![vec![(4.4 - d, 7.0 + d), (9.0 - d, 11.6 + d), (6.9 - d, 13.0 + d), (4.0 - d, 12.6 + d), (3.0 - d, 9.1 + d)]], rgb(DBLUE)));
            v.push(Fill(vec![vec![(7.0 + d, 4.4 - d), (11.6 + d, 9.0 - d), (13.0 + d, 6.9 - d), (12.6 + d, 3.6 - d), (9.1 + d, 3.0 - d)]], rgb(BLUE)));
        }
        Glyph::Logbook => {
            v.push(Fill(vec![round_rect(2.2, 1.2, 11.8, 13.6, 1.7)], rgb(BLUE)));
            v.push(Fill(path("M5 1.2L3.9 1.2C3 1.2 2.2 2 2.2 2.9L2.2 13.1C2.2 14 3 14.8 3.9 14.8L5 14.8Z"), rgb(0x245a99)));
            for (y, x) in [(4.6, 11.6), (7.4, 11.6), (10.2, 9.8)] {
                v.push(Line(vec![(7.2, y), (x, y)], 1.1, Color32::WHITE));
            }
        }
        Glyph::Chart => {
            page(&mut v, (1.4, 1.2), (10.2, 13.0));
            for (y, x) in [(4.2, 8.8), (6.6, 6.4)] {
                v.push(Line(vec![(3.8, y), (x, y)], 1.0, rgb(LINES)));
            }
            v.push(Cut(round_rect(4.7, 8.1, 3.9, 8.5, 0.8)));
            v.push(Cut(round_rect(8.1, 4.9, 3.9, 11.7, 0.8)));
            v.push(Cut(round_rect(11.5, 6.9, 3.9, 9.7, 0.8)));
            for (x, top, col) in [(5.4, 8.8, RED), (8.8, 5.6, BLUE), (12.2, 7.6, GREEN)] {
                v.push(Fill(vec![round_rect(x, top, 2.5, 15.0 - top, 0.6)], rgb(col)));
            }
        }
        Glyph::History => {
            page(&mut v, (1.4, 1.2), (10.2, 13.0));
            for (y, x) in [(4.2, 7.4), (6.6, 6.2), (9.0, 5.4)] {
                v.push(Line(vec![(3.8, y), (x, y)], 1.0, rgb(LINES)));
            }
            v.push(Cut(circle((10.6, 10.6), 5.1)));
            v.push(Fill(vec![circle((10.6, 10.6), 4.3)], rgb(BLUE)));
            v.push(Line(vec![(10.6, 8.0), (10.6, 10.9), (12.6, 10.9)], 1.2, Color32::WHITE));
        }
        Glyph::Camera => {
            v.push(Fill(path("M4.6 4.6L5.8 2.6L10.2 2.6L11.4 4.6Z"), rgb(0x4b5a70)));
            v.push(Fill(vec![round_rect(1.0, 4.0, 14.0, 9.8, 1.8)], rgb(0x64748b)));
            v.push(Fill(vec![circle((8.0, 8.9), 3.7)], rgb(PAPER)));
            v.push(Fill(vec![circle((8.0, 8.9), 2.6)], rgb(BLUE)));
            v.push(Fill(vec![circle((7.1, 8.0), 0.8)], rgb(0xcfe5ff)));
            v.push(Fill(vec![circle((12.9, 6.1), 0.7)], rgb(0xffd45e)));
        }
        Glyph::Image => {
            let frame = round_rect(1.2, 2.4, 13.6, 11.2, 1.6);
            v.push(Fill(vec![frame], rgb(0x8cc4f7)));
            v.push(Fill(vec![circle((11.0, 5.7), 1.5)], rgb(0xffd45e)));
            v.push(Fill(path("M1.2 11.4L5.6 6.8L10 11.2L11.6 9.6L14.8 12.4C14.6 13.1 14 13.6 13.2 13.6L2.8 13.6C1.9 13.6 1.2 12.9 1.2 12Z"), rgb(GREEN)));
        }
        // Dateitransfer: derselbe Ordner, davor freigestellt das Zeichen der Art
        Glyph::Transfer | Glyph::Sftp | Glyph::WebDav => {
            v.push(Fill(path("M1 11.5L1 2.9C1 2.3 1.4 1.9 2 1.9L5.2 1.9L6.8 3.6L12.6 3.6C13.2 3.6 13.6 4 13.6 4.6L13.6 11.5Z"), rgb(0xd9961a)));
            v.push(Fill(vec![round_rect(1.0, 5.0, 12.6, 7.4, 1.2)], rgb(0xffc943)));
            match g {
                // Konsole: läuft über SSH
                Glyph::Sftp => {
                    v.push(Cut(round_rect(5.2, 6.4, 10.8, 9.6, 2.0)));
                    let box_ = round_rect(6.2, 7.4, 9.2, 7.8, 1.3);
                    v.push(Fill(vec![box_.clone()], rgb(DARK)));
                    v.push(Line(box_, 0.7, rgb(0x6b7789)));
                    v.push(Line(vec![(8.1, 9.5), (9.9, 11.2), (8.1, 12.9)], 1.3, rgb(0x5fe08a)));
                    v.push(Line(vec![(11.2, 13.0), (13.3, 13.0)], 1.2, Color32::WHITE));
                }
                Glyph::WebDav => {
                    v.push(Cut(circle((11.0, 11.0), 5.0)));
                    globe(&mut v, (11.0, 11.0), 4.3);
                }
                // Pfeile: hoch grün, runter blau
                _ => {
                    v.push(Cut(round_rect(5.8, 6.2, 10.2, 9.8, 1.6)));
                    v.push(Fill(path("M8.6 6.8L11 9.8L9.5 9.8L9.5 15.2L7.7 15.2L7.7 9.8L6.2 9.8Z"), rgb(GREEN)));
                    v.push(Fill(path("M13 15.4L10.6 12.4L12.1 12.4L12.1 7L13.9 7L13.9 12.4L15.4 12.4Z"), rgb(BLUE)));
                }
            }
        }
        Glyph::TabSwap => {
            v.push(Fill(vec![round_rect(1.2, 5.2, 9.8, 9.4, 1.4)], rgb(DBLUE)));
            v.push(Cut(round_rect(4.0, 0.6, 11.6, 10.6, 2.0)));
            let front = round_rect(5.2, 1.8, 9.4, 8.2, 1.2);
            v.push(Fill(vec![front.clone()], rgb(PAPER)));
            v.push(Line(front, 0.8, rgb(BLUE)));
            v.push(Fill(path("M4.8 4.4L4.8 2.8C4.8 2 5.4 1.4 6.2 1.4L13.6 1.4C14.4 1.4 15 2 15 2.8L15 4.4Z"), rgb(BLUE)));
        }
        Glyph::Check | Glyph::Save => {
            disc(&mut v, GREEN);
            v.push(Line(vec![(4.9, 8.3), (7.1, 10.5), (11.2, 5.8)], 1.7, Color32::WHITE));
        }
        Glyph::Cancel => {
            disc(&mut v, RED);
            v.push(Line(vec![(5.6, 5.6), (10.4, 10.4)], 1.7, Color32::WHITE));
            v.push(Line(vec![(10.4, 5.6), (5.6, 10.4)], 1.7, Color32::WHITE));
        }
        Glyph::Delete | Glyph::Remove => {
            disc(&mut v, RED);
            v.push(Line(vec![(4.9, 8.0), (11.1, 8.0)], 1.9, Color32::WHITE));
        }
        Glyph::Add => {
            disc(&mut v, GREEN);
            v.push(Line(vec![(4.9, 8.0), (11.1, 8.0)], 1.8, Color32::WHITE));
            v.push(Line(vec![(8.0, 4.9), (8.0, 11.1)], 1.8, Color32::WHITE));
        }
        Glyph::FolderUp => {
            v.push(Fill(path("M1.5 12.5L1.5 3.5C1.5 2.9 1.9 2.5 2.5 2.5L5.9 2.5L7.5 4.2L13.5 4.2C14.1 4.2 14.5 4.6 14.5 5.2L14.5 8L14.5 12.5Z"), rgb(0xd9961a)));
            v.push(Fill(vec![round_rect(1.5, 5.7, 13.0, 8.0, 1.2)], rgb(0xffc943)));
            v.push(Fill(path("M8 6.3L11.6 9.9L9.2 9.9L9.2 12.9L6.8 12.9L6.8 9.9L4.4 9.9Z"), rgb(0x15803d)));
        }
        Glyph::Undo => {
            // Vom Pfeil nach rechts, im Halbkreis herum und unten zurück
            let bow = (0..=18).map(|i| (i as f32 * 10.0 - 90.0).to_radians().sin_cos()).map(|(s, c)| (9.8 + 4.0 * c, 9.2 + 4.0 * s));
            v.push(Line(std::iter::once((5.0, 5.2)).chain(bow).chain([(5.6, 13.2)]).collect(), 2.0, rgb(BLUE)));
            v.push(Fill(vec![vec![(1.4, 5.2), (6.2, 1.4), (6.2, 9.0)]], rgb(BLUE)));
        }
        Glyph::Pause => {
            disc(&mut v, 0x3a82d2);
            v.push(Line(vec![(6.2, 5.2), (6.2, 10.8)], 1.9, Color32::WHITE));
            v.push(Line(vec![(9.8, 5.2), (9.8, 10.8)], 1.9, Color32::WHITE));
        }
        Glyph::Info => {
            disc(&mut v, 0x3a82d2);
            v.push(Fill(vec![circle((8.0, 4.9), 1.05)], Color32::WHITE));
            v.push(Line(vec![(8.0, 7.6), (8.0, 11.2)], 1.8, Color32::WHITE));
        }
        Glyph::Error => {
            disc(&mut v, RED);
            v.push(Line(vec![(8.0, 4.6), (8.0, 8.4)], 1.8, Color32::WHITE));
            v.push(Fill(vec![circle((8.0, 11.3), 1.05)], Color32::WHITE));
        }
        Glyph::Help => {
            disc(&mut v, 0x3a82d2);
            v.push(Line(path("M5.8 6.2C5.8 3.4 10.2 3.4 10.2 6.2C10.2 7.8 8 7.7 8 9.2").remove(0), 1.6, Color32::WHITE));
            v.push(Fill(vec![circle((8.0, 11.7), 1.0)], Color32::WHITE));
        }
        Glyph::Warning => {
            let tri = vec![(8.0, 2.4), (14.1, 13.3), (1.9, 13.3), (8.0, 2.4)];
            v.push(Line(tri.clone(), 2.0, rgb(0xffb92e)));
            v.push(Fill(vec![tri], rgb(0xffb92e)));
            v.push(Line(vec![(8.0, 6.2), (8.0, 9.4)], 1.6, rgb(0x4a3200)));
            v.push(Fill(vec![circle((8.0, 12.0), 1.0)], rgb(0x4a3200)));
        }
        Glyph::New => {
            page(&mut v, (2.4, 1.2), (10.4, 13.4));
            for (y, x) in [(6.2, 10.2), (8.6, 8.4)] {
                v.push(Line(vec![(4.9, y), (x, y)], 1.0, rgb(LINES)));
            }
            v.push(Cut(circle((11.6, 11.6), 4.4)));
            v.push(Fill(vec![circle((11.6, 11.6), 3.6)], rgb(GREEN)));
            v.push(Line(vec![(9.8, 11.6), (13.4, 11.6)], 1.2, Color32::WHITE));
            v.push(Line(vec![(11.6, 9.8), (11.6, 13.4)], 1.2, Color32::WHITE));
        }
        Glyph::Clear => {
            page(&mut v, (2.4, 1.2), (11.2, 13.4));
            for (y, x) in [(6.2, 11.0), (8.7, 11.0), (11.2, 8.6)] {
                v.push(Line(vec![(4.9, y), (x, y)], 1.0, rgb(LINES)));
            }
        }
        Glyph::Trash => {
            v.push(Line(vec![(2.4, 4.2), (13.6, 4.2)], 1.7, steel));
            v.push(Line(vec![(6.2, 3.8), (6.2, 2.0), (9.8, 2.0), (9.8, 3.8)], 1.3, steel));
            v.push(Fill(path("M3.4 5.6L12.6 5.6L11.9 13.4C11.8 14.2 11.2 14.8 10.4 14.8L5.6 14.8C4.8 14.8 4.2 14.2 4.1 13.4Z"), rgb(RED)));
            for x in [6.3, 9.7] {
                v.push(Line(vec![(x, 7.8), (x, 12.6)], 1.1, Color32::WHITE));
            }
        }
        Glyph::Edit => {
            v.push(Fill(vec![vec![(1.7, 14.3), (2.8, 10.4), (5.6, 13.2)]], rgb(0xf3cf9f)));
            v.push(Fill(vec![vec![(1.7, 14.3), (2.2, 12.5), (3.5, 13.8)]], rgb(0x3a4658)));
            v.push(Fill(vec![vec![(2.8, 10.4), (9.2, 4.0), (12.0, 6.8), (5.6, 13.2)]], rgb(0xffb02e)));
            v.push(Fill(vec![vec![(3.8, 11.4), (10.2, 5.0), (11.0, 5.8), (4.6, 12.2)]], rgb(0xe28f12)));
            v.push(Fill(vec![vec![(9.2, 4.0), (10.2, 3.0), (13.0, 5.8), (12.0, 6.8)]], rgb(0xb9c2ce)));
            v.push(Fill(path("M10.2 3L11.2 2C11.8 1.4 12.6 1.4 13.2 2L14 2.8C14.6 3.4 14.6 4.2 14 4.800L13 5.800Z"), rgb(RED)));
        }
        Glyph::Copy => {
            v.push(Fill(vec![round_rect(1.6, 1.2, 8.8, 10.4, 1.3)], rgb(0x8cb9ec)));
            v.push(Cut(round_rect(4.4, 3.4, 11.2, 12.4, 1.9)));
            let front = round_rect(5.6, 4.6, 8.8, 10.0, 1.2);
            v.push(Fill(vec![front.clone()], rgb(PAPER)));
            v.push(Line(front, 0.8, rgb(BLUE)));
            for y in [7.6, 9.8, 12.0] {
                v.push(Line(vec![(7.7, y), (12.3, y)], 0.9, rgb(BLUE)));
            }
        }
        Glyph::Refresh => {
            let arc = (2..=30).map(|i| (i as f32 * 10.0).to_radians().sin_cos()).map(|(s, c)| (8.0 + 5.2 * c, 8.2 + 5.2 * s)).collect();
            v.push(Line(arc, 2.0, rgb(GREEN)));
            v.push(Fill(vec![vec![(12.2, 0.9), (13.9, 6.2), (8.7, 6.0)]], rgb(GREEN)));
        }
        Glyph::User => person(&mut v, (8.0, 1.6), 1.0, rgb(0xe5575c)),
        Glyph::Users => {
            person(&mut v, (10.9, 1.3), 0.82, rgb(GREEN));
            v.push(Cut(circle((5.9, 5.8), 3.6)));
            v.push(Cut(path("M0 16C0 11 2 8.7 5.9 8.700C9.8 8.7 11.8 11 11.8 16Z").remove(0)));
            person(&mut v, (5.9, 3.0), 0.9, rgb(BLUE));
        }
        Glyph::Plugin => {
            v.push(Fill(vec![round_rect(1.6, 4.4, 10.4, 10.0, 1.3)], rgb(0xf5a02e)));
            v.push(Fill(vec![circle((6.8, 3.8), 2.1)], rgb(0xf5a02e)));
            v.push(Fill(vec![circle((12.6, 9.4), 2.1)], rgb(0xf5a02e)));
            v.push(Cut(circle((2.2, 9.4), 1.7)));
            v.push(Cut(circle((6.8, 14.0), 1.7)));
        }
        Glyph::Key => {
            let gold = rgb(0xe9a71e);
            v.push(Line(circle((4.9, 8.0), 2.9), 2.0, gold));
            v.push(Line(vec![(8.0, 8.0), (14.2, 8.0)], 1.9, gold));
            v.push(Line(vec![(13.7, 8.0), (13.7, 10.8)], 1.7, gold));
            v.push(Line(vec![(10.7, 8.0), (10.7, 10.2)], 1.6, gold));
        }
        Glyph::SshKey => {
            // Konsole oben links, davor ein Schlüssel
            v.push(Fill(vec![round_rect(0.8, 0.8, 12.6, 8.2, 1.6)], rgb(DARK)));
            v.push(Line(vec![(3.0, 3.2), (5.0, 4.9), (3.0, 6.6)], 1.3, rgb(0x5fe08a)));
            v.push(Line(vec![(6.3, 6.8), (9.2, 6.8)], 1.2, Color32::WHITE));
            let gold = rgb(0xe9a71e);
            v.push(Line(circle((4.6, 12.4), 2.2), 1.7, gold));
            v.push(Line(vec![(6.9, 12.4), (15.0, 12.4)], 1.6, gold));
            v.push(Line(vec![(14.4, 12.4), (14.4, 14.8)], 1.4, gold));
            v.push(Line(vec![(11.8, 12.4), (11.8, 14.4)], 1.4, gold));
        }
        Glyph::Database => {
            v.push(Fill(path("M2.4 3.8L2.4 12.2C2.4 13.6 4.9 14.8 8 14.8C11.1 14.8 13.6 13.6 13.6 12.2L13.6 3.8Z"), rgb(0x14a89d)));
            for y in [7.0f32, 10.4] {
                let line = [(2.4, 0.0), (3.6, 1.2), (5.6, 1.8), (8.0, 2.0), (10.4, 1.8), (12.4, 1.2), (13.6, 0.0)].map(|(x, d)| (x, y + d));
                v.push(Line(line.to_vec(), 1.0, rgb(0xd5f5f1)));
            }
            v.push(Fill(path("M2.4 3.8C2.4 2.4 4.9 1.2 8 1.2C11.1 1.2 13.6 2.4 13.6 3.8C13.6 5.2 11.1 6.4 8 6.4C4.9 6.4 2.4 5.2 2.4 3.8Z"), rgb(0x6fd6cc)));
        }
        Glyph::Wrench => {
            let mut gear = Vec::new();
            for k in 0..8 {
                for (a, r) in [(-15.0f32, 5.0), (-10.0, 7.0), (10.0, 7.0), (15.0, 5.0)] {
                    let (s, c) = (k as f32 * 45.0 + a).to_radians().sin_cos();
                    gear.push((8.0 + r * c, 8.0 + r * s));
                }
            }
            v.push(Fill(vec![gear], steel));
            v.push(Cut(circle((8.0, 8.0), 2.3)));
        }
        Glyph::Exit => {
            v.push(Fill(vec![round_rect(6.2, 1.2, 8.4, 13.6, 1.4)], rgb(0xb9793f)));
            v.push(Fill(vec![circle((12.6, 8.2), 0.8)], rgb(0xffd45e)));
            v.push(Cut(round_rect(2.0, 6.1, 8.9, 3.8, 1.9)));
            v.push(Line(vec![(2.0, 8.0), (9.0, 8.0)], 1.8, rgb(GREEN)));
            v.push(Line(vec![(4.6, 5.2), (1.8, 8.0), (4.6, 10.8)], 1.8, rgb(GREEN)));
        }
        Glyph::ArrowUp | Glyph::ArrowDown => {
            let y = |v: f32| if g == Glyph::ArrowUp { v } else { 16.0 - v };
            v.push(Line(vec![(8.0, y(13.6)), (8.0, y(2.8))], 2.0, rgb(GREEN)));
            v.push(Line(vec![(3.9, y(6.8)), (8.0, y(2.7)), (12.1, y(6.8))], 2.0, rgb(GREEN)));
        }
        Glyph::ArrowLeft | Glyph::ArrowRight => {
            let x = |v: f32| if g == Glyph::ArrowLeft { v } else { 16.0 - v };
            v.push(Line(vec![(x(13.6), 8.0), (x(2.8), 8.0)], 2.0, rgb(GREEN)));
            v.push(Line(vec![(x(6.8), 3.9), (x(2.7), 8.0), (x(6.8), 12.1)], 2.0, rgb(GREEN)));
        }
        Glyph::Palette => {
            for (i, col) in [RED, ORANGE, 0xffc943, GREEN, 0x14a89d, BLUE, 0x8b63e6, 0xe06aa8, STEEL].into_iter().enumerate() {
                v.push(Fill(vec![round_rect(1.2 + (i % 3) as f32 * 4.8, 1.2 + (i / 3) as f32 * 4.8, 4.0, 4.0, 1.0)], rgb(col)));
            }
        }
        Glyph::Wol => {
            v.push(Fill(vec![round_rect(1.0, 3.4, 14.0, 8.2, 1.3)], rgb(GREEN)));
            v.push(Fill(vec![round_rect(3.0, 5.2, 4.2, 4.2, 0.6)], rgb(DARK)));
            v.push(Line(vec![(9.4, 6.0), (12.8, 6.0)], 1.0, rgb(0xcdf3d6)));
            v.push(Line(vec![(9.4, 8.6), (12.8, 8.6)], 1.0, rgb(0xcdf3d6)));
            for x in [3.2, 5.6, 8.0, 10.4] {
                v.push(Fill(vec![round_rect(x, 11.0, 1.7, 2.6, 0.3)], rgb(0xffc230)));
            }
        }
        Glyph::Drive => {
            v.push(Fill(vec![round_rect(1.0, 3.8, 14.0, 8.6, 1.8)], rgb(0xa9b4c3)));
            v.push(Fill(path("M1 8.2L15 8.2L15 10.6C15 11.6 14.2 12.4 13.2 12.4L2.8 12.4C1.8 12.4 1 11.6 1 10.6Z"), rgb(STEEL)));
            v.push(Fill(vec![circle((12.4, 10.3), 1.0)], rgb(LAMP)));
            v.push(Line(vec![(3.4, 10.3), (7.4, 10.3)], 1.0, Color32::WHITE));
        }
        Glyph::Shield => {
            v.push(Fill(path("M8 1.1C9.8 2.5 11.8 3.2 14 3.300L14 7.600C14 11.2 11.6 13.7 8 15C4.4 13.7 2 11.2 2 7.600L2 3.300C4.2 3.2 6.2 2.5 8 1.100Z"), rgb(BLUE)));
            v.push(Fill(path("M8 1.1C9.8 2.5 11.8 3.2 14 3.300L14 7.600C14 11.2 11.6 13.7 8 15Z"), rgb(DBLUE)));
            v.push(Line(vec![(5.2, 8.0), (7.3, 10.1), (10.9, 5.9)], 1.6, Color32::WHITE));
        }
        Glyph::Keyboard => {
            v.push(Fill(vec![round_rect(0.8, 3.6, 14.4, 9.0, 1.7)], rgb(0x64748b)));
            for (y, xs) in [(5.4, &[2.6f32, 5.0, 7.4, 9.8, 12.2][..]), (7.7, &[2.6, 5.0, 7.4, 9.8, 12.2][..])] {
                for x in xs {
                    v.push(Fill(vec![round_rect(*x, y, 1.4, 1.4, 0.3)], rgb(PAPER)));
                }
            }
            v.push(Line(vec![(4.8, 10.7), (11.2, 10.7)], 1.2, rgb(PAPER)));
        }
        Glyph::Certificate => {
            let card = round_rect(1.0, 2.8, 14.0, 10.4, 1.6);
            v.push(Fill(vec![card.clone()], rgb(PAPER)));
            v.push(Line(card, 0.8, rgb(BORDER)));
            v.push(Fill(vec![circle((5.2, 6.5), 1.7)], rgb(ORANGE)));
            v.push(Fill(path("M2.4 11.600C2.4 9.5 3.5 8.8 5.2 8.800C6.9 8.8 8 9.5 8 11.600Z"), rgb(ORANGE)));
            for (y, x) in [(6.2, 13.0), (8.4, 13.0), (10.6, 11.8)] {
                v.push(Line(vec![(9.8, y), (x, y)], 1.0, rgb(STEEL)));
            }
        }
        Glyph::Open => {
            v.push(Fill(path("M1 12.6L1 3.5C1 2.9 1.4 2.5 2 2.5L5.4 2.5L7 4.2L12 4.2C12.6 4.2 13 4.6 13 5.2L13 12.6Z"), rgb(0xd9961a)));
            v.push(Fill(path("M3.6 6.8C3.8 6.4 4.2 6.2 4.6 6.2L14.8 6.2C15.4 6.2 15.8 6.8 15.5 7.3L13 13C12.8 13.4 12.4 13.6 12 13.6L1.8 13.6C1.2 13.6 .9 13.1 1.1 12.6Z"), rgb(YELLOW)));
        }
        Glyph::Bold | Glyph::Italic | Glyph::Underline => {
            let frame = round_rect(1.2, 1.2, 13.6, 13.6, 1.8);
            v.push(Fill(vec![frame], rgb(0x64748b)));
        }
        Glyph::Mail => {
            v.push(Fill(vec![round_rect(1.0, 3.0, 14.0, 10.2, 1.6)], rgb(BLUE)));
            v.push(Line(vec![(2.4, 4.8), (8.0, 9.0), (13.6, 4.8)], 1.3, Color32::WHITE));
        }
        Glyph::News => {
            let frame = round_rect(1.2, 2.2, 13.6, 11.6, 1.4);
            v.push(Fill(vec![frame.clone()], rgb(PAPER)));
            v.push(Line(frame, 0.8, rgb(BORDER)));
            v.push(Fill(vec![round_rect(3.0, 4.2, 4.6, 4.0, 0.6)], rgb(BLUE)));
            for (y, a, b) in [(4.8, 9.4, 12.8), (7.2, 9.4, 12.8), (10.2, 3.4, 12.8), (12.0, 3.4, 10.0)] {
                v.push(Line(vec![(a, y), (b, y)], 0.9, rgb(LINES)));
            }
        }
        // Reine Bedienelemente zeichnet `icons::paint` in der Textfarbe
        Glyph::Pin | Glyph::Close | Glyph::ChevronDown => return None,
    }
    Some(v)
}

/// Liegt `p` in der Fläche (Windungszahl ungleich 0)?
fn inside(rings: &[Vec<P>], p: P) -> bool {
    let mut w = 0;
    for r in rings {
        for (a, b) in r.iter().zip(r.iter().skip(1).chain(r.first())) {
            let side = (b.0 - a.0) * (p.1 - a.1) - (p.0 - a.0) * (b.1 - a.1);
            if a.1 <= p.1 && b.1 > p.1 && side > 0.0 {
                w += 1;
            } else if a.1 > p.1 && b.1 <= p.1 && side < 0.0 {
                w -= 1;
            }
        }
    }
    w != 0
}

/// Quadrat des Abstands von `p` zum Linienzug.
fn dist2(line: &[P], p: P) -> f32 {
    line.windows(2).fold(f32::MAX, |best, s| {
        let (a, b) = (s[0], s[1]);
        let d = (b.0 - a.0, b.1 - a.1);
        let t = (((p.0 - a.0) * d.0 + (p.1 - a.1) * d.1) / (d.0 * d.0 + d.1 * d.1).max(1e-9)).clamp(0.0, 1.0);
        let (x, y) = (p.0 - a.0 - t * d.0, p.1 - a.1 - t * d.1);
        best.min(x * x + y * y)
    })
}

/// Symbol in `n` x `n` Pixeln, `None` wenn es hier keins gibt.
fn render(g: Glyph, n: usize, dark: bool) -> Option<ColorImage> {
    let shapes = shapes(g, dark)?;
    let mut pixels = Vec::with_capacity(n * n);
    let step = 16.0 / (n * SUB) as f32;
    for i in 0..n * n {
        let (x, y) = (i % n, i / n);
        let mut sum = [0u32; 4];
        for s in 0..SUB * SUB {
            let p = (((x * SUB + s % SUB) as f32 + 0.5) * step, ((y * SUB + s / SUB) as f32 + 0.5) * step);
            // Alles ist deckend: die oberste getroffene Fläche zählt
            let hit = shapes.iter().rev().find_map(|sh| match sh {
                Shape::Fill(r, c) => inside(r, p).then_some(Some(*c)),
                Shape::Line(l, w, c) => (dist2(l, p) <= w * w / 4.0).then_some(Some(*c)),
                Shape::Cut(r) => inside(std::slice::from_ref(r), p).then_some(None),
            });
            if let Some(Some(c)) = hit {
                for (s, v) in sum.iter_mut().zip(c.to_array()) {
                    *s += v as u32;
                }
            }
        }
        let k = (SUB * SUB) as u32;
        let [r, g, b, a] = sum.map(|v| ((v + k / 2) / k) as u8);
        pixels.push(Color32::from_rgba_premultiplied(r, g, b, a));
    }
    Some(ColorImage::new([n, n], pixels))
}

type Cache = Arc<Mutex<HashMap<(Glyph, usize, bool), TextureHandle>>>;

/// Zeichnet `g` in das Quadrat `r`, auf ganzen Pixeln. `false`: kein Symbol dieses Moduls.
pub fn paint(p: &Painter, r: Rect, g: Glyph, dark: bool) -> bool {
    let ctx = p.ctx();
    let ppp = ctx.pixels_per_point();
    let n = ((r.width() * ppp).round() as usize).clamp(1, 512);
    let cache: Cache = ctx.data_mut(|d| d.get_temp_mut_or_default::<Cache>(egui::Id::unique("icon_art")).clone());
    let known = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&(g, n, dark)).map(|t| t.id());
    let id = match known {
        Some(id) => id,
        None => {
            let Some(img) = render(g, n, dark) else { return false };
            let t = ctx.load_texture(format!("art-{g:?}-{n}"), img, egui::TextureOptions::NEAREST);
            let id = t.id();
            cache.lock().unwrap_or_else(|e| e.into_inner()).insert((g, n, dark), t);
            id
        }
    };
    let at = egui::pos2((r.left() * ppp).round() / ppp, (r.top() * ppp).round() / ppp);
    let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    p.image(id, Rect::from_min_size(at, egui::Vec2::splat(n as f32 / ppp)), uv, Color32::WHITE);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_reads_absolute_and_relative() {
        let p = path("M1 2L3 -.5Z M0 0c0 0 1 1 2 2 .5 .5 1 1 1 1Z");
        assert_eq!(p[0], [(1.0, 2.0), (3.0, -0.5)]);
        let last = *p[1].last().unwrap();
        assert!((last.0 - 3.0).abs() < 1e-4 && (last.1 - 3.0).abs() < 1e-4, "{last:?}");
        assert_eq!(path(LAND).len(), 3, "drei Landflächen");
    }

    /// Alle Symbole mit eigener Zeichnung füllen ihr Feld, ohne über den Rand zu laufen.
    #[test]
    fn all_icons_render() {
        for g in crate::icons::ALL.iter().map(|(g, _)| *g).filter(|g| !matches!(g, Glyph::Pin | Glyph::Close | Glyph::ChevronDown)).chain([Glyph::FolderRgb(255, 128, 128)]) {
            for n in [16usize, 18, 27] {
                let img = render(g, n, false).unwrap_or_else(|| panic!("{g:?}"));
                let full = img.pixels().iter().filter(|c| c.a() == 255).count();
                assert!(full > n * n / 12, "{g:?} {n}: {full}");
                assert_eq!(img.pixels()[0].a(), 0, "{g:?} {n}: Ecke frei");
            }
        }
        assert!(render(Glyph::Close, 16, false).is_none());
    }

    /// Schwarzer Ordner im dunklen Design und weißer im hellen behalten einen sichtbaren Rand.
    #[test]
    fn extreme_folders_have_an_edge() {
        let mid = |v: u8, dark: bool| {
            let img = render(Glyph::FolderRgb(v, v, v), 32, dark).unwrap();
            img.pixels().iter().filter(|c| c.a() == 255).map(|c| c.r()).fold((255u8, 0u8), |(lo, hi), r| (lo.min(r), hi.max(r)))
        };
        assert!(mid(0, true).1 > 0x60 && mid(255, false).0 < 0xb0);
    }
}
