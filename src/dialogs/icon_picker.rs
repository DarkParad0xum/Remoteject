//! Iconverwaltung (Auswahl, Hinzufügen, Entfernen).
//!
//! Wird in Verbindungs- und Ordnerdialog eingebettet:
//! `picker.show(ctx, app)` liefert `Some(Some(id))` bei Ok, `Some(None)` bei Abbrechen
//! und `None`, solange das Fenster offen ist.

use crate::app::App;
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::model::{new_id, same_id, IconRow};
use crate::ui_util;
use egui::{vec2, Id, Rect, Sense};
use std::sync::{Arc, Mutex};

type Job = Arc<Mutex<Option<Result<Vec<u8>, String>>>>;

pub struct IconPicker {
    id: String,
    selected: Option<String>,
    desc: String,
    job: Option<Job>,
    /// Bilder, in denen noch zum gewählten Icon gescrollt wird (die farbigen Ordner füllen mehr als
    /// eine Seite; im ersten Bild misst das Fenster nur seine Größe)
    scroll_frames: u8,
}

impl IconPicker {
    pub fn new(id: &str, current: &str) -> Self {
        IconPicker { id: id.to_string(), selected: if current.is_empty() { None } else { Some(current.to_string()) }, desc: String::new(), job: None, scroll_frames: 3 }
    }

    /// Alle wählbaren Icons: Systemicons zuerst, dann eigene.
    fn entries(app: &App) -> Vec<(String, String, bool)> {
        // Statusicons (verbunden, Reconnect, gelöscht) sind nicht wählbar
        let status = [icons::ICON_EXTRA1, icons::ICON_EXTRA2, icons::ICON_EXTRA3, icons::ICON_EXTRA4];
        let mut v: Vec<(String, String, bool)> = icons::SYSTEM_ICONS
            .iter()
            .filter(|(id, _)| !status.contains(id))
            .map(|(id, _)| (id.to_string(), t("Systemicon", "System icon").to_string(), true))
            .collect();
        for (id, [r, g, b]) in icons::folder_colors() {
            v.push((id, format!("#{r:02X}{g:02X}{b:02X}"), true));
        }
        for i in &app.icons {
            if i.system || icons::system_glyph(&i.id).is_some() {
                continue;
            }
            let name = if i.name.trim().is_empty() { "Icon".to_string() } else { i.name.clone() };
            v.push((i.id.clone(), name, false));
        }
        v
    }

    pub fn show(&mut self, ctx: &egui::Context, app: &mut App) -> Option<Option<String>> {
        self.poll(app);
        let entries = Self::entries(app);
        if let Some(sel) = &self.selected {
            if !entries.iter().any(|(id, _, _)| same_id(id, sel)) {
                self.selected = None;
            }
        }
        let dark = app.dark();
        let busy = self.job.is_some();
        // Symbole hinzufügen und entfernen nur Administratoren, auswählen jeder, der bearbeiten darf
        let admin = app.is_admin();
        let sel_is_user = self.selected.as_ref().map(|s| entries.iter().any(|(id, _, sys)| same_id(id, s) && !*sys)).unwrap_or(false);
        let mut result: Option<Option<String>> = None;
        let mut add = false;
        let mut remove = false;
        let mut open = true;
        let screen = ctx.content_rect();
        crate::ui_util::titled(ctx, egui::Window::new(t("Iconverwaltung", "Icon management"))
            .id(Id::unique(("icon_picker", self.id.as_str())))
            .collapsible(false)
            .resizable(true)
            .default_size(vec2(440.0, 380.0))
            .default_pos(screen.center() - vec2(220.0, 190.0))
            , Glyph::Image, t("Iconverwaltung", "Icon management"), Some(&mut open), |ui| {
                let list_h = (ui.available_height() - 130.0).max(120.0);
                let pal = app.pal;
                egui::Frame::new()
                    .fill(pal.input_bg)
                    .stroke(egui::Stroke::new(1.0, pal.border))
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical().max_height(list_h).min_scrolled_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(4.0, 2.0);
                                for (id, name, _) in &entries {
                                    let selected = self.selected.as_ref().map(|s| same_id(s, id)).unwrap_or(false);
                                    let (rect, resp) = ui.allocate_exact_size(vec2(100.0, 20.0), Sense::click());
                                    ui_util::name_option(&resp, true, selected, name);
                                    if selected {
                                        ui.painter().rect_filled(rect, 0.0, pal.select);
                                    } else if resp.hovered() {
                                        ui.painter().rect_filled(rect, 0.0, pal.select_weak);
                                    }
                                    let ir = Rect::from_min_size(rect.min + vec2(2.0, 2.0), vec2(16.0, 16.0));
                                    icons::paint_icon_id(ui, ir, id, &app.icon_tex, dark);
                                    let col = if selected { pal.select_text } else { pal.text };
                                    let clip = ui.painter().with_clip_rect(rect);
                                    clip.text(egui::pos2(rect.left() + 21.0, rect.center().y), egui::Align2::LEFT_CENTER, name, egui::TextStyle::Body.resolve(ui.style()), col);
                                    if selected && self.scroll_frames > 0 {
                                        resp.scroll_to_me(Some(egui::Align::Center));
                                    }
                                    let resp = resp.on_hover_text(name.as_str());
                                    if resp.clicked() {
                                        self.selected = Some(id.clone());
                                    }
                                    if resp.double_clicked() {
                                        result = Some(Some(id.clone()));
                                    }
                                }
                            });
                        });
                    });
                self.scroll_frames = self.scroll_frames.saturating_sub(1);
                if admin {
                    ui_util::caption(ui, t("Beschreibung", "Description"));
                    ui.add(egui::TextEdit::singleline(&mut self.desc).desired_width(f32::INFINITY).hint_text(t("Name für ein neues Icon", "Name for a new icon")));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if busy {
                        ui.spinner();
                        ui.label(t("Bild wird umgewandelt ...", "Converting image ..."));
                    }
                    ui_util::footer_right(ui, |ui| {
                        let (o, c) = ui_util::main_or_why(ui, "Ok", self.selected.is_none().then(|| t("Erst ein Icon auswählen.", "Select an icon first.")), t("Abbrechen", "Cancel"));
                        if o.clicked() {
                            result = Some(self.selected.clone());
                        }
                        if c.clicked() {
                            result = Some(None);
                        }
                        if admin {
                            if ui_util::icon_button(ui, Glyph::Add, t("Hinzufügen", "Add"), !busy).clicked() {
                                add = true;
                            }
                            if ui_util::why(ui_util::icon_button(ui, Glyph::Remove, t("Entfernen", "Remove"), sel_is_user), (!sel_is_user).then(|| t("Nur selbst hinzugefügte Icons lassen sich entfernen.", "Only icons you added can be removed."))).clicked() {
                                remove = true;
                            }
                        }
                    });
                });
            });
        if add {
            self.start_add(ctx);
        }
        if remove {
            if let Some(id) = self.selected.clone() {
                let used = app.conns.iter().filter(|c| !c.deleted && same_id(&c.icon, &id)).count() + app.folders.iter().filter(|f| !f.deleted && same_id(&f.icon, &id)).count();
                let text = if used > 0 {
                    tf("Das Icon wird von {} Einträgen verwendet. Trotzdem entfernen?", "The icon is used by {} entries. Remove anyway?", &[&used.to_string()])
                } else {
                    t("Soll das Icon entfernt werden?", "Remove the icon?").to_string()
                };
                app.ask(
                    t("Icon entfernen", "Remove icon"),
                    &text,
                    Box::new(move |app: &mut App| {
                        let r = app.db.delete_icon(&id);
                        if app.store_err(r) {
                            app.reload_icons();
                        }
                    }),
                );
            }
        }
        if !open {
            return Some(None);
        }
        result
    }

    /// Datei wählen und im Hintergrund in ein 16x16- oder 32x32-PNG umwandeln.
    fn start_add(&mut self, ctx: &egui::Context) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter(t("Bilder (*.png, *.ico, *.jpg)", "Images (*.png, *.ico, *.jpg)"), &["png", "ico", "jpg", "jpeg", "bmp", "gif"])
            .add_filter(t("Alle Dateien (*.*)", "All files (*.*)"), &["*"])
            .pick_file()
        else {
            return;
        };
        let job: Job = Arc::new(Mutex::new(None));
        let slot = job.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = convert_icon(&path);
            if let Ok(mut g) = slot.lock() {
                *g = Some(r);
            }
            ctx.request_repaint();
        });
        self.job = Some(job);
    }

    fn poll(&mut self, app: &mut App) {
        let Some(job) = &self.job else { return };
        let res = job.lock().ok().and_then(|mut g| g.take());
        let Some(res) = res else { return };
        self.job = None;
        match res {
            Ok(png) => {
                let name = if self.desc.trim().is_empty() { "Icon".to_string() } else { self.desc.trim().to_string() };
                let row = IconRow { id: new_id(), png, system: false, name };
                let r = app.db.save_icon(&row);
                if app.store_err(r) {
                    app.reload_icons();
                    self.selected = Some(row.id);
                    self.desc.clear();
                }
            }
            Err(e) => app.error(t("Icon hinzufügen", "Add icon"), &e),
        }
    }
}

/// Bild laden (PNG direkt, andere Formate), quadratisch einpassen, als PNG kodieren.
fn convert_icon(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let bytes = if ext == "png" {
        std::fs::read(path).map_err(|e| e.to_string())?
    } else {
        to_png_via_powershell(path)?
    };
    let img = image::load_from_memory(&bytes).map_err(|e| format!("{}: {e}", t("Das Bild konnte nicht gelesen werden", "The image could not be read")))?;
    let (w, h) = (img.width().max(1), img.height().max(1));
    let side: u32 = if w.max(h) <= 16 { 16 } else { 32 };
    let scale = side as f32 / w.max(h) as f32;
    let nw = ((w as f32 * scale).round() as u32).clamp(1, side);
    let nh = ((h as f32 * scale).round() as u32).clamp(1, side);
    let resized = image::imageops::resize(&img.to_rgba8(), nw, nh, image::imageops::FilterType::Lanczos3);
    let mut canvas = image::RgbaImage::new(side, side);
    image::imageops::overlay(&mut canvas, &resized, ((side - nw) / 2) as i64, ((side - nh) / 2) as i64);
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(canvas).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(windows)]
fn to_png_via_powershell(path: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::os::windows::process::CommandExt;
    let dst = crate::winutil::temp_dir().join(format!("{}.png", uuid::Uuid::new_v4()));
    let script = "$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.Drawing; \
        $src=$env:REMOTEJECT_ICON_SRC; $dst=$env:REMOTEJECT_ICON_DST; \
        if ($src -match '\\.ico$') { $bmp=(New-Object System.Drawing.Icon($src, 32, 32)).ToBitmap() } \
        else { $bmp=[System.Drawing.Bitmap]::FromFile($src) }; \
        $bmp.Save($dst, [System.Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()";
    let out = std::process::Command::new(crate::winutil::system_file("WindowsPowerShell\\v1.0\\powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .env("REMOTEJECT_ICON_SRC", path)
        .env("REMOTEJECT_ICON_DST", &dst)
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| e.to_string())?;
    let r = std::fs::read(&dst);
    let _ = std::fs::remove_file(&dst);
    match r {
        Ok(b) if !b.is_empty() => Ok(b),
        _ => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if err.is_empty() { t("Das Bild konnte nicht umgewandelt werden", "The image could not be converted").to_string() } else { err })
        }
    }
}

#[cfg(not(windows))]
fn to_png_via_powershell(_path: &std::path::Path) -> Result<Vec<u8>, String> {
    Err(t("Nur PNG-Dateien werden unterstützt", "Only PNG files are supported").to_string())
}
