//! Tastenfolgen (Optionen > Tastenfolgen): Übersicht mit Filterzeile, Details, Einfügen-Menü.
//! Dazu `send`, das eine Tastenfolge per SendInput an ein Fenster schickt.

use super::logbook::{columns, table, text_cell};
use crate::app::{App, TabView};
use crate::i18n::{t, tf, tk};
use crate::icons::Glyph;
use crate::model::{new_id, KeySequence, Protocol};
use crate::ui_util;
use egui::{vec2, Align, Layout, Stroke};

/// Platzhalter für das Menü "Einfügen": (Menütext, eingefügter Text).
const INSERTS: &[(&str, &str)] = &[
    ("{RETURN}", "{RETURN}"),
    ("{TAB}", "{TAB}"),
    ("{CTRL}", "{CTRL}"),
    ("{ALT}", "{ALT}"),
    ("{DEL}", "{DEL}"),
    ("{WIN}", "{WIN}"),
    ("{END}", "{END}"),
    ("{INSERT}", "{INSERT}"),
    ("{ARROWLEFT}", "{ARROWLEFT}"),
    ("{ARROWRIGHT}", "{ARROWRIGHT}"),
    ("{ARROWUP}", "{ARROWUP}"),
    ("{ARROWDOWN}", "{ARROWDOWN}"),
    ("{POS1}", "{POS1}"),
    ("{USERNAME}", "{USERNAME}"),
    ("{PASSWORD}", "{PASSWORD}"),
    ("{DOMAIN}", "{DOMAIN}"),
];

pub struct KeySeqTab {
    selected: Option<String>,
    form: KeySequence,
    only_for: bool,
    proto: Protocol,
    editing: bool,
    filters: [String; 3],
}

impl KeySeqTab {
    pub fn new(app: &App) -> Self {
        let mut s = Self { selected: None, form: KeySequence::default(), only_for: false, proto: Protocol::ExtApp, editing: false, filters: Default::default() };
        if let Some(k) = app.keyseqs.first() {
            s.load_form(k.clone());
        }
        s
    }

    fn load_form(&mut self, k: KeySequence) {
        self.selected = Some(k.id.clone());
        self.only_for = k.protocol.is_some();
        self.proto = k.protocol.unwrap_or(Protocol::ExtApp);
        self.form = k;
        self.editing = false;
    }

    fn clear_form(&mut self) {
        self.selected = None;
        self.form = KeySequence::default();
        self.only_for = false;
        self.proto = Protocol::ExtApp;
    }

    fn save(&mut self, app: &mut App) {
        let mut k = self.form.clone();
        k.name = k.name.trim().to_string();
        if k.name.is_empty() {
            app.error(t("Tastenfolgen", "Key sequences"), t("Bitte einen Namen angeben.", "Please enter a name."));
            return;
        }
        if k.id.is_empty() {
            k.id = new_id();
        }
        k.protocol = if self.only_for { Some(self.proto) } else { None };
        let r = app.db.save_keyseq(&k);
        if !app.store_err(r) {
            return;
        }
        app.keyseqs = app.db.load_keyseqs();
        app.log("Info", &format!("{} -> {}", t("Tastenfolge gespeichert", "Key sequence saved"), k.name), "Remoteject.Save");
        self.load_form(k);
    }

    fn delete(&mut self, app: &mut App) {
        let Some(id) = self.selected.clone() else { return };
        let name = self.form.name.clone();
        app.ask(
            t("Löschen", "Delete"),
            &tf("Soll die Tastenfolge \"{}\" gelöscht werden?", "Delete the key sequence \"{}\"?", &[&name]),
            Box::new(move |app: &mut App| {
                let r = app.db.delete_keyseq(&id);
                if !app.store_err(r) {
                    return;
                }
                app.keyseqs = app.db.load_keyseqs();
                app.log("Info", &format!("{} -> {}", t("Tastenfolge gelöscht", "Key sequence deleted"), name), "Remoteject.Delete");
            }),
        );
    }

    fn details_ui(&mut self, ui: &mut egui::Ui) {
        let en = self.editing;
        let right_w = 300.0_f32.min(ui.available_width() * 0.35);
        let left_w = ui.available_width() - right_w - 8.0;
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(vec2(left_w, 40.0), Layout::top_down(Align::Min), |ui| {
                ui.label(t("Name", "Name"));
                ui.add_enabled(en, egui::TextEdit::singleline(&mut self.form.name).desired_width(f32::INFINITY));
            });
            ui.allocate_ui_with_layout(vec2(right_w, 40.0), Layout::top_down(Align::Min), |ui| {
                ui.add_enabled(en, egui::Checkbox::new(&mut self.only_for, t("Nur anzeigen bei", "Only show for")));
                ui.add_enabled_ui(en && self.only_for, |ui| {
                    let opts: Vec<(Protocol, String)> = Protocol::ALL.iter().filter(|p| !p.is_transfer()).map(|p| (*p, tk(p.label_key()).to_string())).collect();
                    ui_util::combo(ui, "keyseq_proto", right_w - 12.0, &mut self.proto, &opts);
                });
            });
        });
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(vec2(left_w, 150.0), Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    ui.label(t("Vorlage", "Template"));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled_ui(en, |ui| {
                            ui.menu_button(t("Einfügen", "Insert"), |ui| {
                                ui.set_min_width(170.0);
                                for (label, ins) in INSERTS {
                                    let mut b = ui.button(*label);
                                    if *ins == "{PASSWORD}" {
                                        b = b.on_hover_text(t("In der Verbindung hinterlegtes Kennwort", "Password stored in the connection"));
                                    }
                                    if b.clicked() {
                                        self.form.sequence.push_str(ins);
                                        ui.close();
                                    }
                                }
                                ui.separator();
                                if ui.button(t("Zusatzdaten", "Additional data")).on_hover_text("{CUSTOM:NAME}").clicked() {
                                    self.form.sequence.push_str("{CUSTOM:NAME}");
                                    ui.close();
                                }
                                if ui.button(t("Sleep 5 Sek", "Sleep 5 sec")).on_hover_text("{WAIT:5000}").clicked() {
                                    self.form.sequence.push_str("{WAIT:5000}");
                                    ui.close();
                                }
                            });
                        });
                    });
                });
                ui.add_enabled(en, egui::TextEdit::multiline(&mut self.form.sequence).desired_width(f32::INFINITY).desired_rows(8).font(egui::TextStyle::Monospace));
            });
            ui.allocate_ui_with_layout(vec2(right_w, 150.0), Layout::top_down(Align::Min), |ui| {
                ui.add_space(3.0);
                ui.label(t("Beschreibung", "Description"));
                ui.add_space(3.0);
                ui.add_enabled(en, egui::TextEdit::multiline(&mut self.form.description).desired_width(f32::INFINITY).desired_rows(8));
            });
        });
    }
}

impl TabView for KeySeqTab {
    fn title(&self) -> String {
        t("Tastenfolgen", "Key sequences").to_string()
    }
    fn glyph(&self) -> Glyph {
        Glyph::Keyboard
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        let pal = app.pal;
        // Nur Administratoren ändern Tastenfolgen, alle anderen sehen sie nur
        let admin = app.is_admin();
        if let Some(id) = &self.selected {
            if !self.editing && !app.keyseqs.iter().any(|k| &k.id == id) {
                self.clear_form();
            }
        }
        egui::Panel::bottom("keyseq_details").frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 4, bottom: 0 })).show(ui, |ui| {
            ui_util::group_box(ui, t("Details", "Details"), |ui| self.details_ui(ui));
            ui.add_space(4.0);
            if !admin {
                ui_util::footer_right(ui, ui_util::read_only_hint);
                return;
            }
            ui_util::footer_right(ui, |ui| {
                let ed = self.editing;
                let sel = self.selected.is_some();
                if ui_util::why(ui_util::icon_button(ui, Glyph::Delete, t("Löschen", "Delete"), sel && !ed), if ed { Some(ui_util::while_editing()) } else { (!sel).then(ui_util::pick_first) }).clicked() {
                    self.delete(app);
                }
                if ui_util::icon_button(ui, Glyph::New, t("Neu", "New"), true).clicked() {
                    self.clear_form();
                    self.editing = true;
                }
                let edit_label = if ed { t("Abbrechen", "Cancel") } else { t("Bearbeiten", "Edit") };
                if ui_util::why(ui_util::icon_button(ui, if ed { Glyph::Cancel } else { Glyph::Edit }, edit_label, sel || ed), (!sel && !ed).then(ui_util::pick_first)).clicked() {
                    if ed {
                        match self.selected.clone().and_then(|id| app.keyseqs.iter().find(|k| k.id == id).cloned()) {
                            Some(k) => self.load_form(k),
                            None => {
                                self.clear_form();
                                self.editing = false;
                            }
                        }
                    } else {
                        self.editing = true;
                    }
                }
                if ui_util::why(ui_util::icon_button(ui, Glyph::Save, t("Speichern", "Save"), ed), (!ed).then(ui_util::not_editing)).clicked() {
                    self.save(app);
                }
            });
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            ui_util::group_box(ui, t("Übersicht", "Overview"), |ui| {
                let f: Vec<String> = self.filters.iter().map(|s| s.trim().to_lowercase()).collect();
                let rows: Vec<&KeySequence> = app
                    .keyseqs
                    .iter()
                    .filter(|k| {
                        (f[0].is_empty() || k.name.to_lowercase().contains(&f[0]))
                            && (f[1].is_empty() || k.description.to_lowercase().contains(&f[1]))
                            && (f[2].is_empty() || k.sequence.to_lowercase().contains(&f[2]))
                    })
                    .collect();
                let h = ui.available_height() - 58.0;
                let cols = columns(ui.available_width(), &[1.0, 1.0, 1.0]);
                let heads = [t("Name", "Name"), t("Beschreibung", "Description"), t("Tastenfolge", "Key sequence")];
                let mut clicked: Option<KeySequence> = None;
                let selected = self.selected.clone();
                let filters = &mut self.filters;
                egui::Frame::new().fill(pal.grid_bg).stroke(Stroke::new(1.0, pal.grid_line)).show(ui, |ui| {
                    table(ui, "keyseq_table", cols, h)
                        .header(48.0, |mut head| {
                            for (i, name) in heads.iter().enumerate() {
                                head.col(|ui| {
                                    let rect = ui.max_rect().expand2(vec2(4.0, 2.0));
                                    ui.painter().rect_filled(rect, 0.0, pal.grid_header);
                                    ui.painter().line_segment([rect.right_top(), rect.right_bottom()], Stroke::new(1.0, pal.grid_line));
                                    ui.painter().line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, pal.grid_line));
                                    ui.vertical_centered(|ui| {
                                        ui.add_sized([ui.available_width(), 20.0], egui::Label::new(*name).selectable(false).truncate());
                                        ui.add(egui::TextEdit::singleline(&mut filters[i]).desired_width(ui.available_width() - 2.0));
                                    });
                                });
                            }
                        })
                        .body(|body| {
                            body.rows(22.0, rows.len(), |mut row| {
                                let k = rows[row.index()];
                                row.set_selected(selected.as_deref() == Some(k.id.as_str()));
                                row.col(|ui| text_cell(ui, &k.name));
                                row.col(|ui| text_cell(ui, &k.description.replace(['\r', '\n'], " ")));
                                row.col(|ui| text_cell(ui, &k.sequence.replace(['\r', '\n'], " ")));
                                if row.response().clicked() {
                                    clicked = Some(k.clone());
                                }
                            });
                        });
                });
                if let Some(k) = clicked {
                    self.load_form(k);
                }
            });
        });
    }
}

// ---------------------------------------------------------------------------
// Senden

#[derive(Debug, PartialEq)]
enum Seg {
    Text(String),
    Token(String),
}

/// Zerlegt "abc{RETURN}def" in Text- und Token-Abschnitte. Ein "{" ohne "}" bleibt Text.
fn parse(seq: &str) -> Vec<Seg> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut rest = seq;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        match after.find('}') {
            Some(j) if !after[..j].contains('{') => {
                text.push_str(&rest[..i]);
                if !text.is_empty() {
                    out.push(Seg::Text(std::mem::take(&mut text)));
                }
                out.push(Seg::Token(after[..j].to_string()));
                rest = &after[j + 1..];
            }
            _ => {
                text.push_str(&rest[..=i]);
                rest = after;
            }
        }
    }
    text.push_str(rest);
    if !text.is_empty() {
        out.push(Seg::Text(text));
    }
    out
}

/// Scancode (Satz 1) und Extended-Flag der Sondertasten.
fn token_key(name: &str) -> Option<(u16, bool)> {
    Some(match name {
        "RETURN" | "ENTER" => (28, false),
        "TAB" => (15, false),
        "DEL" | "DELETE" => (83, true),
        "END" => (79, true),
        "INSERT" => (82, true),
        "ARROWLEFT" => (75, true),
        "ARROWRIGHT" => (77, true),
        "ARROWUP" => (72, true),
        "ARROWDOWN" => (80, true),
        "POS1" | "HOME" => (71, true),
        _ => return None,
    })
}

fn modifier_key(name: &str) -> Option<(u16, bool)> {
    Some(match name {
        "CTRL" => (29, false),
        "ALT" => (56, false),
        "WIN" => (91, true),
        _ => return None,
    })
}

/// Eine Tastenfolge wurde abgebrochen, weil ihr Fenster nicht mehr vorn war (`send`). Die Oberfläche
/// holt es im nächsten Bild ab und meldet es.
pub static ABORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Gehen Tasten gerade an `target`? Das Fenster selbst, sein Hauptfenster (eingebettet) oder ein
/// Dialog desselben Programms ist vorn.
#[cfg(windows)]
fn is_front(target: crate::winutil::Hwnd) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetAncestor, GetForegroundWindow, GetWindowThreadProcessId, GA_ROOT};
    // SAFETY: reine Abfragen, ungültige Handles liefern 0
    unsafe {
        let front = GetForegroundWindow();
        let (mut a, mut b) = (0u32, 0u32);
        GetWindowThreadProcessId(front, &mut a);
        GetWindowThreadProcessId(target as _, &mut b);
        !front.is_null() && b != 0 && (GetAncestor(front, GA_ROOT) == GetAncestor(target as _, GA_ROOT) || a == b)
    }
}

/// Schickt eine Tastenfolge an ein Fenster. Läuft blockierend (WAIT), also in einem Thread aufrufen.
/// `SendInput` tippt immer ins Fenster, das gerade vorn ist: ist es nicht mehr das Ziel (in einer
/// Pause weggeklickt), endet die Folge, sonst landete ein Kennwort im falschen Programm.
#[cfg(windows)]
pub fn send(target: crate::winutil::Hwnd, sequence: &str, spec: &crate::session::LaunchSpec) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let pause = |ms: u64| std::thread::sleep(std::time::Duration::from_millis(ms));
    crate::winutil::bring_to_front(target);
    crate::winutil::focus(target);
    pause(250);

    let stopped = std::cell::Cell::new(false);
    let send_inputs = |ins: &[INPUT]| {
        // Loslassen immer, sonst bliebe Strg oder Win gedrückt
        // SAFETY: nur Tastatureingaben, `ki` ist gesetzt
        let only_up = ins.iter().all(|i| unsafe { i.Anonymous.ki.dwFlags } & KEYEVENTF_KEYUP != 0);
        if !only_up && (stopped.get() || !is_front(target)) {
            stopped.set(true);
            return;
        }
        // SAFETY: `ins` lebt über den Aufruf, Länge und Größe passen
        unsafe {
            SendInput(ins.len() as u32, ins.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
    };
    let sc_input = |sc: u16, ext: bool, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: sc,
                dwFlags: KEYEVENTF_SCANCODE | if ext { KEYEVENTF_EXTENDEDKEY } else { 0 } | if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let vk_input = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let uni_input = |ch: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: 0, wScan: ch, dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 } },
    };

    // gedrückt gehaltene Modifier (CTRL/ALT/WIN) bis zur nächsten Taste
    let mut held: Vec<(u16, bool)> = Vec::new();
    let release = |held: &mut Vec<(u16, bool)>| {
        let ins: Vec<INPUT> = held.drain(..).rev().map(|(sc, ext)| sc_input(sc, ext, true)).collect();
        if !ins.is_empty() {
            send_inputs(&ins);
        }
    };
    let tap = |sc: u16, ext: bool, held: &mut Vec<(u16, bool)>| {
        send_inputs(&[sc_input(sc, ext, false), sc_input(sc, ext, true)]);
        release(held);
    };
    let type_text = |s: &str, held: &mut Vec<(u16, bool)>| {
        let mut first = true;
        for ch in s.chars() {
            if ch == '\r' {
                continue;
            }
            if ch == '\n' {
                tap(28, false, held);
                first = false;
                continue;
            }
            if first && !held.is_empty() {
                // mit gehaltenem Modifier: echte Taste statt Unicode (z. B. Strg+A)
                let units: Vec<u16> = ch.to_string().encode_utf16().collect();
                let scan = unsafe { VkKeyScanW(units[0]) };
                if scan != -1 {
                    let vk = (scan as u16) & 0xff;
                    let shift = (scan as u16 >> 8) & 1 != 0;
                    let mut ins = Vec::new();
                    if shift {
                        ins.push(vk_input(VK_SHIFT, false));
                    }
                    ins.push(vk_input(vk, false));
                    ins.push(vk_input(vk, true));
                    if shift {
                        ins.push(vk_input(VK_SHIFT, true));
                    }
                    send_inputs(&ins);
                    release(held);
                    first = false;
                    continue;
                }
                release(held);
            }
            first = false;
            for u in ch.to_string().encode_utf16() {
                send_inputs(&[uni_input(u, false), uni_input(u, true)]);
            }
        }
    };

    for seg in parse(sequence) {
        if stopped.get() {
            break;
        }
        match seg {
            Seg::Text(s) => type_text(&s, &mut held),
            Seg::Token(raw) => {
                let name = raw.trim().to_uppercase();
                if let Some((sc, ext)) = modifier_key(&name) {
                    send_inputs(&[sc_input(sc, ext, false)]);
                    held.push((sc, ext));
                } else if let Some((sc, ext)) = token_key(&name) {
                    tap(sc, ext, &mut held);
                } else if spec.has_cred && name == "USERNAME" {
                    type_text(&spec.login().0, &mut held);
                } else if spec.has_cred && name == "PASSWORD" {
                    type_text(&spec.login().1, &mut held);
                } else if spec.has_cred && name == "DOMAIN" {
                    type_text(&spec.domain, &mut held);
                } else if let Some(key) = raw.trim().strip_prefix("CUSTOM:").or_else(|| raw.trim().strip_prefix("custom:")) {
                    // Nur die Zusatzdaten der Verbindung, Vergleich ohne Groß/Klein
                    let v = spec.conn_extra.iter().find(|nv| nv.name.trim().eq_ignore_ascii_case(key.trim())).map(|nv| nv.value.clone()).unwrap_or_default();
                    type_text(&v, &mut held);
                } else if let Some(ms) = name.strip_prefix("WAIT:").and_then(|v| v.trim().parse::<u64>().ok()) {
                    // Ohne gültige Zahl kein Warten, der Token wird dann als Text getippt
                    release(&mut held);
                    pause(ms.min(600_000));
                } else {
                    type_text(&format!("{{{raw}}}"), &mut held);
                }
            }
        }
    }
    release(&mut held);
    if stopped.get() {
        ABORTED.store(true, std::sync::atomic::Ordering::Relaxed);
        crate::web::wake();
    }
}

#[cfg(not(windows))]
pub fn send(_target: crate::winutil::Hwnd, _sequence: &str, _spec: &crate::session::LaunchSpec) {}

/// Schritt einer Tastenfolge als Scancodes: Tasten (Scancode, erweitert, losgelassen) oder Pause.
#[derive(Debug, PartialEq)]
pub enum Step {
    Keys(Vec<(u8, bool, bool)>),
    Wait(u64),
}

/// Tastenfolge nur aus Scancodes, für das RDP-Steuerelement (SendKeys kennt keine Unicode-Zeichen).
/// Zeichen werden über das Tastaturlayout dieses Rechners in Tasten übersetzt, die Sitzung muss
/// also dasselbe Layout haben. Zeichen ohne Taste fallen weg (zurückgegeben als zweiter Wert, fürs
/// Logbuch; aus Kennwort und Zusatzdaten nur als `*`).
pub fn plan_scancodes(sequence: &str, spec: &crate::session::LaunchSpec) -> (Vec<Step>, Vec<char>) {
    let mut steps: Vec<Step> = Vec::new();
    let mut missing = Vec::new();
    let mut held: Vec<(u8, bool)> = Vec::new();
    let mut keys: Vec<(u8, bool, bool)> = Vec::new();
    fn release(held: &mut Vec<(u8, bool)>, keys: &mut Vec<(u8, bool, bool)>) {
        for (sc, ext) in held.drain(..).rev() {
            keys.push((sc, ext, true));
        }
    }
    fn tap(sc: u8, ext: bool, held: &mut Vec<(u8, bool)>, keys: &mut Vec<(u8, bool, bool)>) {
        keys.push((sc, ext, false));
        keys.push((sc, ext, true));
        release(held, keys);
    }
    let type_text = |s: &str, held: &mut Vec<(u8, bool)>, keys: &mut Vec<(u8, bool, bool)>, missing: &mut Vec<char>| {
        for ch in s.chars() {
            match ch {
                '\r' => continue,
                '\n' => tap(28, false, held, keys),
                _ => match char_key(ch) {
                    Some((sc, ext, mods)) => {
                        for &m in &mods {
                            keys.push((m, false, false));
                        }
                        tap(sc, ext, held, keys);
                        for &m in mods.iter().rev() {
                            keys.push((m, false, true));
                        }
                    }
                    None => missing.push(ch),
                },
            }
        }
    };
    for seg in parse(sequence) {
        match seg {
            Seg::Text(s) => type_text(&s, &mut held, &mut keys, &mut missing),
            Seg::Token(raw) => {
                let name = raw.trim().to_uppercase();
                if let Some((sc, ext)) = modifier_key(&name) {
                    keys.push((sc as u8, ext, false));
                    held.push((sc as u8, ext));
                } else if let Some((sc, ext)) = token_key(&name) {
                    tap(sc as u8, ext, &mut held, &mut keys);
                } else if spec.has_cred && name == "USERNAME" {
                    type_text(&spec.login().0, &mut held, &mut keys, &mut missing);
                } else if spec.has_cred && name == "PASSWORD" {
                    let n = missing.len();
                    type_text(&spec.login().1, &mut held, &mut keys, &mut missing);
                    missing[n..].fill('*');
                } else if spec.has_cred && name == "DOMAIN" {
                    type_text(&spec.domain, &mut held, &mut keys, &mut missing);
                } else if let Some(key) = raw.trim().strip_prefix("CUSTOM:").or_else(|| raw.trim().strip_prefix("custom:")) {
                    let v = spec.conn_extra.iter().find(|nv| nv.name.trim().eq_ignore_ascii_case(key.trim())).map(|nv| nv.value.clone()).unwrap_or_default();
                    let n = missing.len();
                    type_text(&v, &mut held, &mut keys, &mut missing);
                    missing[n..].fill('*');
                } else if let Some(ms) = name.strip_prefix("WAIT:").and_then(|v| v.trim().parse::<u64>().ok()) {
                    release(&mut held, &mut keys);
                    if !keys.is_empty() {
                        steps.push(Step::Keys(std::mem::take(&mut keys)));
                    }
                    steps.push(Step::Wait(ms.min(600_000)));
                } else {
                    type_text(&format!("{{{raw}}}"), &mut held, &mut keys, &mut missing);
                }
            }
        }
    }
    release(&mut held, &mut keys);
    if !keys.is_empty() {
        steps.push(Step::Keys(keys));
    }
    (steps, missing)
}

/// Zeichen -> (Scancode, erweitert, Modifier-Scancodes) über das Tastaturlayout dieses Rechners.
/// AltGr-Zeichen (z. B. @ auf deutscher Tastatur) als Strg+Alt.
#[cfg(windows)]
fn char_key(ch: char) -> Option<(u8, bool, Vec<u8>)> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, VkKeyScanW, MAPVK_VK_TO_VSC_EX};
    let mut units = [0u16; 2];
    if ch.encode_utf16(&mut units).len() != 1 {
        return None;
    }
    // SAFETY: reine Abfragen des Tastaturlayouts
    let scan = unsafe { VkKeyScanW(units[0]) };
    if scan == -1 {
        return None;
    }
    let vk = (scan as u16 & 0xff) as u32;
    let state = (scan as u16 >> 8) & 0xff;
    if state & !0x07 != 0 {
        return None; // Hankaku/Kana-Zustände: nicht abbildbar
    }
    let sc = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
    if sc == 0 {
        return None;
    }
    let ext = sc & 0xff00 == 0xe000;
    let mut mods = Vec::new();
    if state & 0x02 != 0 {
        mods.push(29); // Strg
    }
    if state & 0x04 != 0 {
        mods.push(56); // Alt
    }
    if state & 0x01 != 0 {
        mods.push(42); // Umschalt
    }
    Some(((sc & 0xff) as u8, ext, mods))
}

#[cfg(not(windows))]
fn char_key(_ch: char) -> Option<(u8, bool, Vec<u8>)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_spec() -> crate::session::LaunchSpec {
        use crate::model::*;
        crate::session::LaunchSpec {
            conn_id: String::new(),
            name: String::new(),
            host: String::new(),
            protocol: Protocol::Rdp,
            settings: ProtoSettings::default_for(Protocol::Rdp),
            username: String::new(),
            password: String::new(),
            domain: String::new(),
            cred_extra: CredentialExtra::default(),
            tab_size: (0, 0),
            rdp_cfg: RdpConfig::default(),
            vnc_cfg: VncConfig::default(),
            putty_cfg: PuttyConfig::default(),
            hyperv_vm: None,
            mac: String::new(),
            description: String::new(),
            extra: Vec::new(),
            conn_extra: Vec::new(),
            has_cred: false,
            may_reveal: true,
            start_dir: String::new(),
        }
    }

    #[test]
    fn scancode_plan_tokens_and_waits() {
        let spec = test_spec();
        let (steps, missing) = plan_scancodes("{CTRL}{TAB}{WAIT:500}{RETURN}", &spec);
        assert!(missing.is_empty());
        assert_eq!(
            steps,
            vec![
                Step::Keys(vec![(29, false, false), (15, false, false), (15, false, true), (29, false, true)]),
                Step::Wait(500),
                Step::Keys(vec![(28, false, false), (28, false, true)]),
            ]
        );
    }

    /// Buchstaben und Großbuchstaben über das Layout dieses Rechners (Umschalt davor)
    #[cfg(windows)]
    #[test]
    fn scancode_plan_text() {
        let spec = test_spec();
        let (steps, _) = plan_scancodes("aA", &spec);
        let Step::Keys(k) = &steps[0] else { panic!() };
        assert_eq!(k, &vec![(30, false, false), (30, false, true), (42, false, false), (30, false, false), (30, false, true), (42, false, true)]);
    }

    #[test]
    fn parse_segments() {
        assert_eq!(
            parse("ab{RETURN}{CUSTOM:x}c{d"),
            vec![Seg::Text("ab".into()), Seg::Token("RETURN".into()), Seg::Token("CUSTOM:x".into()), Seg::Text("c{d".into())]
        );
        assert_eq!(parse("{a{TAB}"), vec![Seg::Text("{a".into()), Seg::Token("TAB".into())]);
    }
    /// Zeichen ohne Taste aus dem Kennwort stehen nicht im Logbuch, nur dass es welche gab.
    #[cfg(windows)]
    #[test]
    fn missing_password_chars_are_masked() {
        let mut spec = test_spec();
        spec.has_cred = true;
        spec.password = "a\u{4e2d}\u{1F600}".into();
        let (_, missing) = plan_scancodes("{PASSWORD}\u{4e2e}", &spec);
        assert_eq!(missing, ['*', '*', '\u{4e2e}']);
    }

    /// Ist das Zielfenster nicht vorn, tippt `send` nichts und meldet den Abbruch.
    #[cfg(windows)]
    #[test]
    fn keys_only_into_front_window() {
        use std::sync::atomic::Ordering::Relaxed;
        assert!(!is_front(0 as _));
        ABORTED.store(false, Relaxed);
        send(0 as _, "abc", &test_spec());
        assert!(ABORTED.swap(false, Relaxed));
    }
}
