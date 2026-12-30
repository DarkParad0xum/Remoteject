//! Verbindungscheck (Anzeigen > Verbindungscheck): prüft je Protokoll, ob die nötigen
//! Programme vorhanden sind. Beim Start wird der Tab nur bei Fehlern geöffnet (`has_errors`).

use super::logbook::proto_glyph;
use crate::app::{App, TabView};
use crate::i18n::{t, tf, tk};
use crate::icons::{self, Glyph};
use crate::model::{Protocol, ProtoSettings, PuttyConfig, VncApp, VncConfig, VncSettings};
use crate::ui_util;
use egui::{vec2, Align, Layout, Sense};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Ok,
    Warn,
    Error,
}

struct Check {
    proto: Protocol,
    items: Vec<(Level, String)>,
}

const WEBVIEW2_GUID: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";

#[cfg(windows)]
fn reg_string(hklm: bool, subkey: &str, value: &str) -> Option<String> {
    use crate::winutil::wide;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let root = if hklm { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
    let mut buf = vec![0u16; 512];
    let mut size: u32 = (buf.len() * 2) as u32;
    let (k, v) = (wide(subkey), wide(value));
    let r = unsafe { RegGetValueW(root, k.as_ptr(), v.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr() as *mut _, &mut size) };
    if r != 0 {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]).trim_end_matches('\0').to_string())
}

#[cfg(not(windows))]
fn reg_string(_hklm: bool, _subkey: &str, _value: &str) -> Option<String> {
    None
}

/// Version der WebView2-Runtime (Evergreen), wenn installiert.
pub fn webview2_version() -> Option<String> {
    let paths = [
        (true, format!("SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\{WEBVIEW2_GUID}")),
        (true, format!("SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\{WEBVIEW2_GUID}")),
        (false, format!("Software\\Microsoft\\EdgeUpdate\\Clients\\{WEBVIEW2_GUID}")),
    ];
    paths.iter().filter_map(|(hklm, k)| reg_string(*hklm, k, "pv")).find(|v| !v.trim().is_empty() && v.trim() != "0.0.0.0")
}

/// ssh.exe von Windows (OpenSSH-Client) oder aus PATH.
pub fn ssh_path() -> Option<String> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let sys = Path::new(&windir).join("System32").join("OpenSSH").join("ssh.exe");
    if sys.is_file() {
        return Some(sys.display().to_string());
    }
    let path = std::env::var("PATH").ok()?;
    std::env::split_paths(&path).filter(|d| d.is_absolute()).map(|d| d.join("ssh.exe")).find(|p| p.is_file()).map(|p| p.display().to_string())
}

fn run_checks(app: &App) -> Vec<Check> {
    let mut out = Vec::new();
    // RDP
    let mut rdp = Vec::new();
    let mstsc = crate::proto_rdp::mstsc_path();
    if Path::new(&mstsc).is_file() {
        rdp.push((Level::Ok, t("mstsc.exe (Remotedesktopverbindung) wurde gefunden.", "mstsc.exe (Remote Desktop Connection) was found.").to_string()));
    } else {
        rdp.push((Level::Error, tf("mstsc.exe wurde nicht gefunden! ({})", "mstsc.exe was not found! ({})", &[&mstsc])));
    }
    let vmc = crate::proto_rdp::vmconnect_path();
    if Path::new(&vmc).is_file() {
        rdp.push((Level::Ok, t("vmconnect.exe (Hyper-V Konsole) wurde gefunden.", "vmconnect.exe (Hyper-V console) was found.").to_string()));
    } else {
        rdp.push((
            Level::Warn,
            t(
                "vmconnect.exe wurde nicht gefunden. Für Hyper-V Konsolen die Hyper-V-Verwaltungstools installieren.",
                "vmconnect.exe was not found. Install the Hyper-V management tools for Hyper-V consoles.",
            )
            .to_string(),
        ));
    }
    out.push(Check { proto: Protocol::Rdp, items: rdp });

    // PuTTY
    let mut putty = Vec::new();
    let pcfg: PuttyConfig = app.db.get_config(Protocol::Putty);
    let ssh = ssh_path();
    match crate::session::putty_exe(&pcfg) {
        Some(p) => {
            let in_dir = Path::new(&p).parent().map(|d| d == crate::winutil::exe_dir()).unwrap_or(false);
            if in_dir {
                putty.push((Level::Ok, t("Putty.exe wurde im Programmverzeichnis gefunden.", "Putty.exe was found in the program directory.").to_string()));
            } else {
                putty.push((Level::Ok, tf("Putty.exe wurde gefunden: {}", "Putty.exe was found: {}", &[&p])));
            }
        }
        None => {
            let lvl = if ssh.is_some() { Level::Warn } else { Level::Error };
            putty.push((lvl, t("Putty.exe wurde nicht im Programmverzeichnis gefunden!", "Putty.exe was not found in the program directory!").to_string()));
        }
    }
    match &ssh {
        Some(p) => putty.push((Level::Ok, tf("ssh.exe (OpenSSH) ist vorhanden und kann für SSH-Verbindungen genutzt werden: {}", "ssh.exe (OpenSSH) is available for SSH connections: {}", &[p]))),
        None => putty.push((Level::Warn, t("ssh.exe (OpenSSH-Client) ist nicht installiert.", "ssh.exe (OpenSSH client) is not installed.").to_string())),
    }
    out.push(Check { proto: Protocol::Putty, items: putty });

    // VNC
    let mut vnc = Vec::new();
    let vcfg: VncConfig = app.db.get_config(Protocol::Vnc);
    let viewers = [("TightVNC", VncApp::TightVnc, vcfg.tightvnc_path.trim().to_string()), ("UltraVNC", VncApp::UltraVnc, vcfg.ultravnc_path.trim().to_string())];
    // Was die Verbindungen wirklich benutzen
    let used: Vec<VncSettings> = app
        .conns
        .iter()
        .filter(|c| !c.deleted && c.protocol == Protocol::Vnc)
        .filter_map(|c| match app.effective_settings(c) {
            ProtoSettings::Vnc(v) => Some(v),
            _ => None,
        })
        .collect();
    vnc.push(match webview2_version() {
        Some(_) => (Level::Ok, t("Der eingebaute VNC-Viewer ist bereit, ein anderes Programm ist nicht nötig.", "The built-in VNC viewer is ready, no other program is needed.").to_string()),
        None => (
            if used.iter().any(|v| v.builtin) { Level::Error } else { Level::Warn },
            t("Der eingebaute VNC-Viewer braucht die Microsoft Edge WebView2 Runtime, sie wurde nicht gefunden.", "The built-in VNC viewer needs the Microsoft Edge WebView2 Runtime, which was not found.").to_string(),
        ),
    });
    #[cfg(windows)]
    if used.iter().any(|v| v.builtin && v.ssh_tunnel) {
        vnc.push(match crate::vnc::ssh::find_exe() {
            Ok(p) => (Level::Ok, tf("ssh.exe für den SSH-Tunnel ist vorhanden: {}", "ssh.exe for the SSH tunnel is available: {}", &[&p.display().to_string()])),
            Err(e) => (Level::Error, e),
        });
    }
    for (name, kind, p) in &viewers {
        if p.is_empty() {
            if used.iter().any(|v| !v.builtin && v.app == *kind) {
                vnc.push((
                    Level::Warn,
                    tf(
                        "Für {} ist kein Pfad eingetragen (Optionen > Einstellungen > Programme), Verbindungen mit diesem Viewer starten nicht.",
                        "No path is set for {} (Options > Settings > Programs), connections with this viewer do not start.",
                        &[name],
                    ),
                ));
            }
        } else if Path::new(p).is_file() {
            vnc.push((Level::Ok, tf("{} Viewer wurde gefunden: {}", "{} viewer was found: {}", &[name, p])));
        } else {
            vnc.push((Level::Error, tf("{} Viewer wurde nicht gefunden: {}", "{} viewer was not found: {}", &[name, p])));
        }
    }
    out.push(Check { proto: Protocol::Vnc, items: vnc });

    // Web
    let web = match webview2_version() {
        Some(v) => vec![(Level::Ok, tf("Microsoft Edge WebView2 Runtime ist installiert (Version {}).", "Microsoft Edge WebView2 Runtime is installed (version {}).", &[&v]))],
        None => vec![(
            Level::Error,
            t(
                "Microsoft Edge WebView2 Runtime wurde nicht gefunden! Web-Verbindungen im Tab sind nicht möglich.",
                "Microsoft Edge WebView2 Runtime was not found! Web connections in a tab are not possible.",
            )
            .to_string(),
        )],
    };
    out.push(Check { proto: Protocol::Web, items: web });

    // Externe Anwendung
    out.push(Check { proto: Protocol::ExtApp, items: vec![(Level::Ok, t("Keine Abhängigkeiten vorhanden.", "No dependencies.").to_string())] });
    out
}

/// Gibt es Fehler bei einem Protokoll, das von mindestens einer Verbindung genutzt wird?
pub fn has_errors(app: &App) -> bool {
    run_checks(app)
        .iter()
        .filter(|c| app.conns.iter().any(|x| !x.deleted && x.protocol == c.proto))
        .any(|c| c.items.iter().any(|(l, _)| *l == Level::Error))
}

pub struct RequirementsTab {
    checks: Vec<Check>,
    checked_at: String,
}

impl RequirementsTab {
    pub fn new(app: &App) -> Self {
        let mut s = Self { checks: Vec::new(), checked_at: String::new() };
        s.recheck(app);
        s
    }

    fn recheck(&mut self, app: &App) {
        self.checks = run_checks(app);
        self.checked_at = chrono::Local::now().format(&crate::i18n::date_time_format("%H:%M:%S")).to_string();
    }
}

fn level_glyph(l: Level) -> Glyph {
    match l {
        Level::Ok => Glyph::Check,
        Level::Warn => Glyph::Warning,
        Level::Error => Glyph::Error,
    }
}

impl TabView for RequirementsTab {
    fn title(&self) -> String {
        t("Verbindungscheck", "Connection check").to_string()
    }
    fn glyph(&self) -> Glyph {
        Glyph::Search
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        let pal = app.pal;
        let dark = app.dark();
        let errors = self.checks.iter().flat_map(|c| c.items.iter()).filter(|(l, _)| *l == Level::Error).count();
        let warns = self.checks.iter().flat_map(|c| c.items.iter()).filter(|(l, _)| *l == Level::Warn).count();
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
            icons::paint(ui.painter(), r, if errors > 0 { Glyph::Error } else if warns > 0 { Glyph::Warning } else { Glyph::Check }, dark);
            ui.vertical(|ui| {
                ui.label(egui::RichText::new(t("Verbindungscheck", "Connection check")).size(15.0).color(pal.label_blue));
                let summary = if errors > 0 {
                    tf("{} Fehler, {} Warnungen", "{} errors, {} warnings", &[&errors.to_string(), &warns.to_string()])
                } else if warns > 0 {
                    tf("Keine Fehler, {} Warnungen", "No errors, {} warnings", &[&warns.to_string()])
                } else {
                    t("Alle Voraussetzungen sind erfüllt.", "All requirements are met.").to_string()
                };
                ui.label(egui::RichText::new(format!("{summary}  ({})", self.checked_at)).color(pal.text_weak));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui_util::icon_button_w(ui, Glyph::Refresh, t("Erneut prüfen", "Check again"), true, 110.0).clicked() {
                    self.recheck(app);
                }
            });
        });
        ui.add_space(4.0);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for c in &self.checks {
                let used = app.conns.iter().filter(|x| !x.deleted && x.protocol == c.proto).count();
                let title = format!("{}  ({})", tk(c.proto.label_key()), tf("{} Verbindungen", "{} connections", &[&used.to_string()]));
                ui_util::group_box(ui, &title, |ui| {
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                        icons::paint(ui.painter(), r, proto_glyph(c.proto), dark);
                        ui.vertical(|ui| {
                            for (l, text) in &c.items {
                                ui.horizontal(|ui| {
                                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                                    icons::paint(ui.painter(), r, level_glyph(*l), dark);
                                    let col = match l {
                                        Level::Error => pal.danger,
                                        _ => pal.text,
                                    };
                                    ui.label(egui::RichText::new(text.as_str()).color(col));
                                });
                            }
                        });
                    });
                });
                ui.add_space(2.0);
            }
        });
    }
}
