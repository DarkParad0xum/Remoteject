//! Plugin "RDP Datei Import (*.rdp)": Assistent Dateien laden > Ziel wählen > Import.
//! Liest .rdp-Dateien (UTF-16 LE mit BOM oder UTF-8) und legt je Datei eine RDP-Verbindung an, alle
//! zusammen in einem Vorgang. Ein erneuter Import legt sie noch einmal an (anders als beim RDM-Import).

use super::{saved, wizard, wizard_buttons};
use crate::app::{App, DialogView};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::model::{Connection, Credential, GatewayMode, ProtoSettings, Protocol, RdpDisplay, RdpSettings, SettingProfile, Where3};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Assistent öffnen; `folder` wird als Zielordner vorgewählt.
pub fn open(app: &mut App, folder: Option<String>) {
    // In die gemeinsame Datenbank importieren nur Administratoren, in den eigenen persönlichen
    // Bereich jede Rolle
    if !super::may_open_import(app) {
        return;
    }
    // Ein Ordner, in den das Konto nicht importieren darf, ist kein Ziel
    let folder = folder.filter(|f| super::may_import_into(app, f));
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    app.open_dialog(Box::new(RdpImport {
        id: format!("rdp_import_{n}"),
        page: 0,
        files: Vec::new(),
        folder,
        settings: false,
        log: Vec::new(),
        queue: Vec::new(),
        finished: false,
    }));
}

struct RdpImport {
    id: String,
    page: u8,
    files: Vec<(PathBuf, bool)>,
    folder: Option<String>,
    settings: bool,
    log: Vec<String>,
    /// Zu importierende Dateien, bis der Import gelaufen ist
    queue: Vec<PathBuf>,
    finished: bool,
}

fn is_rdp(p: &Path) -> bool {
    p.extension().map(|e| e.eq_ignore_ascii_case("rdp")).unwrap_or(false)
}

impl RdpImport {
    fn add_file(&mut self, p: PathBuf) {
        if p.is_dir() {
            self.add_dir(&p);
            return;
        }
        if !is_rdp(&p) {
            return;
        }
        if !self.files.iter().any(|(f, _)| f == &p) {
            self.files.push((p, true));
        }
    }

    fn add_dir(&mut self, dir: &Path) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut list: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && is_rdp(p)).collect();
        list.sort();
        for p in list {
            self.add_file(p);
        }
    }

    fn label(p: &Path) -> String {
        p.display().to_string()
    }

    fn page_files(&mut self, ui: &mut egui::Ui, app: &App) {
        let pal = app.pal;
        ui.horizontal(|ui| {
            if ui.button(t("Dateien wählen", "Select files")).clicked() {
                if let Some(list) = rfd::FileDialog::new().add_filter(t("RDP Dateien (*.rdp)", "RDP files (*.rdp)"), &["rdp"]).pick_files() {
                    for p in list {
                        self.add_file(p);
                    }
                }
            }
            if ui.button(t("Ordner wählen", "Select folder")).clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    self.add_dir(&d);
                }
            }
            if ui.button(t("Auswahl leeren", "Clear selection")).clicked() {
                self.files.clear();
            }
        });
        ui.add_space(6.0);
        let h = (ui.available_height() - 24.0).max(150.0);
        let mut items: Vec<(String, bool)> = self.files.iter().map(|(p, on)| (Self::label(p), *on)).collect();
        super::checked_list(ui, &pal, &format!("{}_files", self.id), h, &mut items);
        for (f, (_, on)) in self.files.iter_mut().zip(items) {
            f.1 = on;
        }
        ui.weak(t("Dateien können auch per Drag & Drop hier abgelegt werden.", "Files can also be dropped here."));
    }

    fn page_target(&mut self, ui: &mut egui::Ui, app: &App) {
        let pal = app.pal;
        let names: Vec<String> = self.files.iter().filter(|f| f.1).map(|(p, _)| p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()).collect();
        ui.label(t("Gewählte Verbindungen", "Selected connections"));
        let h = (ui.available_height() - 90.0).max(100.0);
        super::plain_list(ui, &pal, &format!("{}_sel", self.id), h, &names, false);
        ui.add_space(8.0);
        ui.label(t("Zielordner", "Target folder"));
        let mut opts: Vec<(Option<String>, String)> = vec![(None, String::new())];
        opts.extend(super::folder_options(app).into_iter().map(|(id, p)| (Some(id), p)));
        crate::ui_util::combo(ui, (self.id.as_str(), "folder"), ui.available_width().min(320.0), &mut self.folder, &opts);
        ui.add_space(8.0);
        ui.checkbox(&mut self.settings, t("Einstellungen übernehmen", "Apply settings")).on_hover_text(t(
            "Die Einstellungen der RDP Datei werden als Verbindungseinstellungen übernommen.\nAnsonsten werden nur die Verbindungsziele importiert",
            "The settings of the RDP file are applied as connection settings.\nOtherwise only the connection targets are imported",
        ));
    }

    fn page_import(&mut self, ui: &mut egui::Ui, app: &App) {
        let pal = app.pal;
        let h = (ui.available_height() - 4.0).max(150.0);
        super::plain_list(ui, &pal, &format!("{}_log", self.id), h, &self.log, true);
    }

    /// Import im zweiten Bild der Seite: das erste zeigt, dass er läuft.
    fn step(&mut self, app: &mut App, ctx: &egui::Context) {
        if self.page != 2 || self.finished {
            return;
        }
        if self.log.is_empty() {
            self.log.push(t("Import läuft ...", "Importing ...").to_string());
            ctx.request_repaint();
            return;
        }
        self.finished = true;
        self.log.clear();
        let files = std::mem::take(&mut self.queue);
        let folder = self.folder.clone().unwrap_or_else(|| crate::model::ROOT_FOLDER.to_string());
        match import_files(app, &folder, &files, self.settings, &mut self.log) {
            Ok((new, skipped)) => {
                let text = tf("Import abgeschlossen: {} Verbindungen neu, {} Dateien übersprungen", "Import finished: {} connections new, {} files skipped", &[&new.to_string(), &skipped.to_string()]);
                app.log(if skipped > 0 { "Warning" } else { "Info" }, &format!("RDP Import -> {text}"), "Plugin.RdpImport");
                self.log.push(text);
            }
            Err(e) => super::import_failed(app, &mut self.log, "RDP Import", "Plugin.RdpImport", &e),
        }
    }
}

impl DialogView for RdpImport {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        self.step(app, ctx);
        // Abgelegte Dateien
        if self.page == 0 {
            let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
            for p in dropped {
                self.add_file(p);
            }
        }
        let pal = app.pal;
        let page = self.page;
        let heading = match page {
            0 => t("Dateien laden", "Load files"),
            1 => t("Ziel wählen", "Select target"),
            _ => "Import",
        };
        let importing = page == 2 && !self.finished;
        let mut next = false;
        let mut cancel = false;
        let mut finish = false;
        let id = self.id.clone();
        let app_ref: &App = app;
        let out = {
            let this = &mut *self;
            wizard(
                ctx,
                &pal,
                &id,
                "RDP-Import",
                Glyph::Monitor,
                page > 0 && page < 2,
                heading,
                |ui| match page {
                    0 => this.page_files(ui, app_ref),
                    1 => this.page_target(ui, app_ref),
                    _ => this.page_import(ui, app_ref),
                },
                |ui| {
                    let (main, main_on) = if page == 2 { (t("Fertig", "Finish"), !importing) } else { (t("Weiter", "Next"), true) };
                    let (go, stop) = wizard_buttons(ui, main, main_on, page < 2 || importing);
                    if stop {
                        cancel = true;
                    }
                    if go && page == 2 {
                        finish = true;
                    } else if go {
                        next = true;
                    }
                },
            )
        };
        if out.back && self.page == 1 {
            self.page = 0;
        }
        if next {
            match self.page {
                0 => {
                    if !self.files.iter().any(|f| f.1) {
                        app.error(t("Kein Eintrag gewählt", "No entry selected"), t("Sie müssen mindestens einen Eintrag markieren", "You must check at least one entry"));
                    } else {
                        self.page = 1;
                    }
                }
                1 => match &self.folder {
                    Some(f) if app.folder(f).is_some() => match super::check_target(app, f) {
                        Err(e) => app.error(t("Zielordner", "Target folder"), &e),
                        Ok(()) => {
                            self.queue = self.files.iter().filter(|f| f.1).map(|(p, _)| p.clone()).collect();
                            self.log.clear();
                            self.finished = false;
                            self.page = 2;
                            ctx.request_repaint();
                        }
                    },
                    _ => app.error(t("Fehlende Informationen", "Missing information"), t("Es muss ein Ordner gewählt werden", "A folder must be selected")),
                },
                _ => {}
            }
        }
        if cancel || out.close {
            if importing {
                self.queue.clear();
                self.log = vec![t("Import abgebrochen, es wurde nichts übernommen.", "Import cancelled, nothing was imported.").to_string()];
                self.finished = true;
                return !out.close;
            }
            return false;
        }
        !finish
    }
}

// ---------------------------------------------------------------------------
// .rdp-Dateien lesen

/// Text einer .rdp-Datei: UTF-16 LE/BE mit BOM, UTF-8 mit/ohne BOM, UTF-16 ohne BOM erkannt an Nullbytes.
pub(crate) fn decode_text(b: &[u8]) -> String {
    let utf16 = |data: &[u8], le: bool| -> String {
        let u: Vec<u16> = data.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&u)
    };
    if b.starts_with(&[0xFF, 0xFE]) {
        return utf16(&b[2..], true);
    }
    if b.starts_with(&[0xFE, 0xFF]) {
        return utf16(&b[2..], false);
    }
    if b.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&b[3..]).to_string();
    }
    let zeros_odd = b.iter().skip(1).step_by(2).take(200).filter(|x| **x == 0).count();
    if b.len() >= 4 && zeros_odd * 2 > b.len().min(400) / 2 {
        return utf16(b, true);
    }
    String::from_utf8_lossy(b).to_string()
}

/// Schlüssel (klein geschrieben) -> Wert, aus Zeilen "schlüssel:typ:wert".
pub(crate) fn parse_rdp(bytes: &[u8]) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for line in decode_text(bytes).lines() {
        let line = line.trim_matches(|c: char| c == '\u{feff}' || c.is_whitespace());
        let mut it = line.splitn(3, ':');
        let (Some(k), Some(_ty), Some(v)) = (it.next(), it.next(), it.next()) else { continue };
        m.insert(k.trim().to_lowercase(), v.trim().to_string());
    }
    m
}

/// Importiert alle Dateien in einem Vorgang: scheitert das Speichern, bleibt keine Verbindung davon.
/// Dateien, die sich nicht lesen lassen oder kein Ziel nennen, werden übersprungen und stehen im
/// Protokoll `log`. Liefert die Anzahl der neuen Verbindungen und der übersprungenen Dateien.
fn import_files(app: &mut App, folder: &str, files: &[PathBuf], with_settings: bool, log: &mut Vec<String>) -> Result<(usize, usize), String> {
    let mut found = Vec::new();
    for path in files {
        match std::fs::read(path).map(|b| parse_rdp(&b)) {
            Err(e) => log.push(format!("{}: {e}", tf("Datei nicht lesbar, übersprungen: {}", "File not readable, skipped: {}", &[&path.display().to_string()]))),
            Ok(k) if address(&k).0.is_empty() => log.push(tf("Kein Ziel in der Datei, übersprungen: {}", "No target in the file, skipped: {}", &[&path.display().to_string()])),
            Ok(k) => found.push((path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), k)),
        }
    }
    if !found.is_empty() {
        app.grouped(|app| found.iter().try_for_each(|(name, k)| import_one(app, folder, name, k, with_settings)))?;
    }
    log.extend(found.iter().map(|(name, _)| tf("Verbindung angelegt -> {}", "Connection created -> {}", &[name])));
    Ok((found.len(), files.len() - found.len()))
}

/// Host und Port aus `full address`
fn address(k: &HashMap<String, String>) -> (String, Option<u16>) {
    crate::target::split_port(k.get("full address").map(String::as_str).unwrap_or(""))
}

/// Legt die Verbindung (und bei Bedarf eigene Einstellungen und Anmeldedaten) an.
fn import_one(app: &mut App, folder: &str, name: &str, k: &HashMap<String, String>, with_settings: bool) -> Result<(), crate::fault::Fault> {
    let (host, port) = address(k);
    let mut c = Connection::new(folder, Protocol::Rdp);
    c.name = name.to_string();
    c.target = host.clone();
    let int = |key: &str| -> Option<i64> { k.get(key).and_then(|v| v.trim().parse::<i64>().ok()) };
    let flag = |key: &str| -> Option<bool> { int(key).map(|v| v != 0) };
    let text = |key: &str| -> Option<String> { k.get(key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) };

    if with_settings {
        let mut s = match app.inherited_settings(folder, Protocol::Rdp) {
            Some(ProtoSettings::Rdp(r)) => r,
            _ => RdpSettings::default(),
        };
        if let Some(p) = port {
            s.port = p;
        }
        if let Some(v) = flag("redirectprinters") {
            s.printers = v;
        }
        if let Some(v) = flag("redirectsmartcards") {
            s.smartcards = v;
        }
        if let Some(v) = flag("redirectclipboard") {
            s.clipboard = v;
        }
        if let Some(v) = flag("disable wallpaper") {
            s.background = !v;
        }
        if let Some(v) = flag("disable full window drag") {
            s.show_drag_contents = !v;
        }
        if let Some(v) = flag("disable menu anims") {
            s.menu_animations = !v;
        }
        if let Some(v) = flag("allow font smoothing") {
            s.font_smoothing = v;
        }
        if let Some(v) = flag("disable themes") {
            s.themes = !v;
        }
        if let Some(v) = flag("bitmapcachepersistenable") {
            s.bitmap_caching = v;
        }
        if let Some(v) = flag("connect to console").or_else(|| flag("administrative session")) {
            s.console = v;
        }
        if let Some(v) = flag("redirectdrives") {
            s.all_drives = v;
        }
        if let Some(d) = k.get("drivestoredirect") {
            let d = d.trim();
            if d == "*" {
                s.all_drives = true;
            } else if !d.is_empty() {
                let list: Vec<String> = d
                    .split(';')
                    .map(str::trim)
                    .filter(|x| x.len() >= 2 && x.as_bytes()[1] == b':')
                    .map(|x| format!("{}:\\", x[..1].to_uppercase()))
                    .collect();
                if !list.is_empty() {
                    s.all_drives = false;
                    s.drives = list;
                }
            }
        }
        if let Some(v) = flag("networkautodetect") {
            s.auto_detect_quality = v;
        }
        if let Some(v) = int("keyboardhook") {
            s.keyboard_hook = match v {
                0 => Where3::Local,
                1 => Where3::Remote,
                _ => Where3::Third,
            };
        }
        if let Some(v) = text("loadbalanceinfo") {
            s.load_balance_info = v;
        }
        if let Some(v) = text("gatewayhostname") {
            s.gateway_server = v;
        }
        if let Some(v) = int("gatewayusagemethod") {
            // Wert wird als Gateway-Typ übernommen: 1 angegeben,
            // 2 automatisch mit Umgehung lokaler Adressen, 3 automatisch, sonst keins
            s.gateway = match v {
                1 => GatewayMode::Specified,
                2 | 3 => GatewayMode::Auto,
                _ => GatewayMode::None,
            };
            s.gateway_bypass_local = v == 2;
        }
        if let (Some(w), Some(h)) = (int("desktopwidth"), int("desktopheight")) {
            if w > 0 && h > 0 {
                s.resolution = format!("{w}x{h}");
            }
        }
        if let Some(v) = int("session bpp") {
            if matches!(v, 8 | 15 | 16 | 24 | 32) {
                s.color_depth = v as u8;
            }
        }
        if let Some(v) = int("audiomode") {
            s.sound = match v {
                0 => Where3::Local,
                1 => Where3::Remote,
                _ => Where3::Third,
            };
        }
        if let Some(v) = flag("audiocapturemode") {
            s.audio_capture = v;
        }
        // Vollbild: jeder Monitor ein eigener (use multimon) vor über alle gespannt (span monitors)
        if let Some(v) = int("screen mode id") {
            s.display = if v != 2 {
                RdpDisplay::Tab
            } else if flag("use multimon").unwrap_or(false) {
                RdpDisplay::FullscreenMulti
            } else if flag("span monitors").unwrap_or(false) {
                RdpDisplay::FullscreenAll
            } else {
                RdpDisplay::Fullscreen
            };
        }
        if let Some(v) = flag("smart sizing") {
            s.smart_sizing = v;
        }
        if let Some(v) = flag("dynamic resolution") {
            s.dynamic_resolution = v;
        }
        if let Some(v) = flag("compression") {
            s.disable_compression = !v;
        }
        if let Some(v) = int("authentication level") {
            if (0..=2).contains(&v) {
                s.server_auth = v as u8;
            }
        }
        if let Some(v) = flag("enablecredsspsupport") {
            s.disable_nla = !v;
        }
        if let Some(v) = flag("enablerdsaadauth") {
            s.entra_auth = v;
        }
        if let Some(v) = flag("redirectcomports") {
            s.com_ports = v;
        }
        if let Some(v) = text("devicestoredirect") {
            s.pnp_devices = v == "*";
        }
        if let Some(v) = text("camerastoredirect") {
            s.cameras = v == "*";
        }
        if let Some(v) = text("usbdevicestoredirect") {
            s.usb_devices = v == "*";
        }
        if let Some(v) = text("alternate shell") {
            s.start_program_enabled = true;
            s.start_program = v;
            s.start_dir = text("shell working directory").unwrap_or_default();
        }
        if let Some(v) = flag("remoteapplicationmode") {
            s.remoteapp = v;
        }
        if let Some(v) = text("remoteapplicationprogram") {
            s.remoteapp_program = v;
        }
        if let Some(v) = text("remoteapplicationcmdline") {
            s.remoteapp_args = v;
        }
        // Eigene Einstellungen und Anmeldedaten im Bereich des Zielordners (wie beim Verschieben)
        let mut p = SettingProfile::new(Protocol::Rdp, false);
        p.data = ProtoSettings::Rdp(s);
        p.scope = folder.to_string();
        c.setting = Some(p.id.clone());
        saved(app.save_profile(p))?;
    } else if let Some(p) = port {
        // ohne eigene Einstellungen bleibt ein abweichender Port im Ziel
        if p != 3389 {
            c.target = format!("{}:{p}", crate::target::bracketed(&host));
        }
    }

    // Benutzer und Domäne als eigene Anmeldedaten (ohne Kennwort); "nur Ziele" lässt auch sie weg
    if let Some(user) = text("username").filter(|_| with_settings) {
        let mut cr = Credential::new(Protocol::Rdp, false);
        let domain = text("domain").unwrap_or_default();
        match user.split_once('\\') {
            Some((d, u)) if domain.is_empty() => {
                cr.domain = d.to_string();
                cr.username = u.to_string();
            }
            _ => {
                cr.username = user;
                cr.domain = domain;
            }
        }
        cr.extra.save_password = false;
        cr.scope = folder.to_string();
        c.credential = Some(cr.id.clone());
        saved(app.save_cred(cr))?;
    }
    Ok(saved(app.save_conn(c))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_bom() {
        let s = "full address:s:srv01:3390\r\nusername:s:DOM\\pat\r\n";
        let mut b = vec![0xFF, 0xFE];
        for u in s.encode_utf16() {
            b.extend_from_slice(&u.to_le_bytes());
        }
        let m = parse_rdp(&b);
        assert_eq!(m.get("full address").map(String::as_str), Some("srv01:3390"));
        assert_eq!(address(&m), ("srv01".to_string(), Some(3390)));
    }

    /// "Nur Ziele": IPv6 behält den Port hinter eckigen Klammern, Benutzer und Einstellungen bleiben weg.
    #[test]
    fn targets_only_keeps_port_and_drops_user() {
        let (_g, mut app) = crate::testutil::demo_app("rdpimport-ziele", None);
        let k = parse_rdp(b"full address:s:[2001:db8::5]:3390\r\nusername:s:FIRMA\\anna\r\nscreen mode id:i:2\r\n");
        import_one(&mut app, crate::model::ROOT_FOLDER, "Nur Ziel", &k, false).unwrap();
        let c = app.conns.iter().find(|c| c.name == "Nur Ziel").cloned().expect("importiert");
        assert_eq!((c.target.as_str(), c.credential, c.setting), ("[2001:db8::5]:3390", None, None));
        assert_eq!(crate::target::host_of(&c.target), "2001:db8::5");
    }

    /// Mehrere Dateien: Unlesbares und Dateien ohne Ziel werden genannt und zählen nicht mit. Lehnt
    /// der Speicher ab, kommt der Fehler zurück und es bleibt nichts.
    #[test]
    fn import_files_counts_and_rolls_back() {
        let write = |dir: &Path| -> Vec<PathBuf> {
            let files = [("eins", "full address:s:srv-1\r\nusername:s:anna\r\n"), ("zwei", "full address:s:srv-2\r\n"), ("leer", "screen mode id:i:2\r\n")];
            let mut v: Vec<PathBuf> = files
                .iter()
                .map(|(n, text)| {
                    let p = dir.join(format!("{n}.rdp"));
                    std::fs::write(&p, text).unwrap();
                    p
                })
                .collect();
            v.push(dir.join("fehlt.rdp"));
            v
        };
        {
            let (_g, mut app) = crate::testutil::demo_app("rdpimport-viele", None);
            let files = write(&crate::winutil::data_dir());
            let mut log = Vec::new();
            let n = app.conns.len();
            assert_eq!(import_files(&mut app, crate::model::ROOT_FOLDER, &files, true, &mut log), Ok((2, 2)), "{log:?}");
            assert!(log.iter().any(|l| l.contains("leer.rdp")) && log.iter().any(|l| l.contains("fehlt.rdp")), "{log:?}");
            app.reload_all();
            assert_eq!(app.conns.len(), n + 2);
        }
        let (_g, mut app) = crate::testutil::demo_app("rdpimport-viele", Some("leser"));
        let files = write(&crate::winutil::data_dir());
        let mut log = Vec::new();
        let (n, creds) = (app.conns.len(), app.creds.len());
        assert!(import_files(&mut app, crate::model::ROOT_FOLDER, &files, true, &mut log).is_err());
        assert!(!log.iter().any(|l| l.contains("->")), "kein Erfolg gemeldet: {log:?}");
        assert!(app.new_dialogs.is_empty(), "eine Meldung, nicht eine je Eintrag");
        assert_eq!((app.conns.len(), app.creds.len()), (n, creds));
    }

    /// Vollbild mit `use multimon:i:1` wird "Vollbild (Mehrere Monitore)", mit `span monitors:i:1`
    /// "Vollbild (Über alle Monitore gespannt)", ohne beides schlicht Vollbild.
    /// Lastausgleich einer RDS-Sammlung kommt mit, samt Doppelpunkten, und geht genauso wieder hinaus.
    #[test]
    fn import_load_balance_info() {
        let (_g, mut app) = crate::testutil::demo_app("rdpimport-lb", None);
        import_one(&mut app, crate::model::ROOT_FOLDER, "Sammlung", &parse_rdp(b"full address:s:broker.example.test\r\nloadbalanceinfo:s:tsv://MS Terminal Services Plugin.1.Buero\r\n"), true).unwrap();
        let c = app.conns.iter().find(|c| c.name == "Sammlung").cloned().expect("importiert");
        let prof = app.profile(c.setting.as_deref().expect("eigene Einstellungen")).cloned().unwrap();
        let crate::model::ProtoSettings::Rdp(s) = &prof.data else { panic!("RDP") };
        assert_eq!(s.load_balance_info, "tsv://MS Terminal Services Plugin.1.Buero");
    }

    #[test]
    fn import_multimon_and_span() {
        let (_g, mut app) = crate::testutil::demo_app("rdpimport-multimon", None);
        let cases: [(&str, &[u8], RdpDisplay); 4] = [
            ("Mehrfach", b"full address:s:srv-a\r\nscreen mode id:i:2\r\nuse multimon:i:1\r\nspan monitors:i:0\r\n", RdpDisplay::FullscreenMulti),
            ("Gespannt", b"full address:s:srv-b\r\nscreen mode id:i:2\r\nuse multimon:i:0\r\nspan monitors:i:1\r\n", RdpDisplay::FullscreenAll),
            ("Einfach", b"full address:s:srv-c\r\nscreen mode id:i:2\r\nuse multimon:i:0\r\nspan monitors:i:0\r\n", RdpDisplay::Fullscreen),
            ("Fenster", b"full address:s:srv-d\r\nscreen mode id:i:1\r\nuse multimon:i:1\r\n", RdpDisplay::Tab),
        ];
        for (name, file, want) in cases {
            import_one(&mut app, crate::model::ROOT_FOLDER, name, &parse_rdp(file), true).unwrap();
            let c = app.conns.iter().find(|c| c.name == name).cloned().expect("importiert");
            let prof = app.profile(c.setting.as_deref().expect("eigene Einstellungen")).cloned().unwrap();
            match prof.data {
                ProtoSettings::Rdp(r) => assert_eq!(r.display, want, "{name}"),
                other => panic!("{name}: {other:?}"),
            }
        }
    }

    /// Import in einen geschützten Ordner: eigene Einstellungen und Anmeldedaten liegen in dessen
    /// Bereich, ein Nicht-Mitglied liest weder Benutzer noch Einstellungen.
    #[test]
    fn import_into_protected_folder() {
        use crate::model::same_id;
        use crate::store::Store;
        let (_g, mut app) = crate::testutil::demo_app("rdpimport", None);
        let rz = crate::testutil::demo_protected(&app).expect("geschützter Ordner der Demo");
        let k = parse_rdp(b"full address:s:srv-imp:3390\r\nusername:s:FIRMA\\rz-import\r\n");
        import_one(&mut app, &rz.id, "Importiert", &k, true).unwrap();
        assert!(app.new_dialogs.is_empty(), "gespeichert");
        app.reload_all();
        let c = app.conns.iter().find(|c| c.name == "Importiert").cloned().expect("importiert");
        let cred = app.cred(c.credential.as_deref().unwrap()).cloned().unwrap();
        let prof = app.profile(c.setting.as_deref().unwrap()).cloned().unwrap();
        assert_eq!((cred.username.as_str(), cred.domain.as_str()), ("rz-import", "FIRMA"));
        assert!(same_id(&cred.scope, &rz.id) && same_id(&prof.scope, &rz.id), "{} {}", cred.scope, prof.scope);
        let leser = app.demo_store_as("leser").expect("leser");
        assert!(!leser.load_credentials().iter().any(|x| same_id(&x.id, &cred.id) || x.username == "rz-import"));
        assert!(!leser.load_settings().iter().any(|x| same_id(&x.id, &prof.id)));
    }

    /// Ein Leser importiert in seinen persönlichen Bereich: Einstellungen und Anmeldedaten liegen
    /// mit der Verbindung im Bereich, ein anderes Konto sieht nichts davon.
    #[test]
    fn reader_imports_rdp_into_own_area() {
        use crate::model::same_id;
        use crate::store::Store;
        let (_g, mut app) = crate::testutil::demo_app("rdpimport-leser", Some("leser"));
        let area = app.personal.clone().expect("Bereich aus seed_demo");
        let k = parse_rdp(b"full address:s:srv-eigen:3390\r\nusername:s:FIRMA\\eigen\r\n");
        import_one(&mut app, &area, "Eigener Import", &k, true).unwrap();
        assert!(app.new_dialogs.is_empty(), "gespeichert");
        app.reload_all();
        let c = app.conns.iter().find(|c| c.name == "Eigener Import").cloned().expect("importiert");
        let cred = app.cred(c.credential.as_deref().unwrap()).cloned().unwrap();
        let prof = app.profile(c.setting.as_deref().unwrap()).cloned().unwrap();
        assert!(same_id(&c.parent, &area) && same_id(&cred.scope, &area) && same_id(&prof.scope, &area), "{} {}", cred.scope, prof.scope);
        let other = app.demo_store_as("bearbeiter").expect("bearbeiter");
        assert!(!other.load_connections().iter().any(|x| same_id(&x.id, &c.id)));
        assert!(!other.load_credentials().iter().any(|x| same_id(&x.id, &cred.id) || x.username == "eigen"));
        assert!(!other.load_settings().iter().any(|x| same_id(&x.id, &prof.id)));
    }
}
