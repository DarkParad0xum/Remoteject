//! Mitgelieferte Plugins (Active Directory Import, RDP-Datei-Import, Port Scanner,
//! Microsoft Remoteunterstützung, Externe Verknüpfungen).
//! Aktiv ist ein Plugin, wenn sein Name (`Plugin::file`) in der Tabelle `Plugins` steht. Unbekannte
//! Einträge dort bleiben ohne Wirkung.

pub mod ad_import;
pub mod extlink;
pub mod msra;
pub mod rdm_import;
pub mod rdp_import;

use crate::app::App;
use crate::i18n::{t, tf, tk};
use crate::icons::{self, Glyph};
use crate::model::{same_id, Connection, Plugin, ROOT_FOLDER};
use crate::mainui::mi_enabled;
use crate::theme::Palette;
use egui::{pos2, vec2, Align2, Color32, Rect, Sense, Stroke, Ui};
use std::cell::RefCell;
use std::time::{Duration, Instant};

thread_local! {
    /// Aktivierte Plugins, einmal je Frame aus der Datenbank gelesen.
    static ENABLED: RefCell<(u64, Vec<String>)> = const { RefCell::new((u64::MAX, Vec::new())) };
}

/// Ist das Plugin aktiviert? Liest die Liste höchstens einmal je Frame.
pub fn enabled(app: &App, p: Plugin) -> bool {
    ENABLED.with(|c| {
        let mut c = c.borrow_mut();
        if c.0 != app.frame_no {
            *c = (app.frame_no, app.db.enabled_plugins());
        }
        c.1.iter().any(|f| f.eq_ignore_ascii_case(p.file()))
    })
}

fn glyph_of(p: Plugin) -> Glyph {
    match p {
        Plugin::AdImport => Glyph::Users,
        Plugin::ExternalLink => Glyph::AppWindow,
        Plugin::Msra => Glyph::Help,
        Plugin::PortScanner => Glyph::Search,
        Plugin::RdpImport => Glyph::Monitor,
        Plugin::RdmImport => Glyph::Open,
    }
}

/// Einträge des Plugins-Menüs mit ihren Untereinträgen, für Screenreader bei geschlossenem Menü.
pub fn menu_labels(app: &App) -> Vec<(String, Vec<&'static str>)> {
    let mut out = Vec::new();
    for p in Plugin::ALL {
        if !enabled(app, p) {
            continue;
        }
        let items = match p {
            Plugin::AdImport | Plugin::RdpImport | Plugin::RdmImport => vec![t("Assistent starten", "Start wizard")],
            Plugin::PortScanner => vec![t("Scanner Öffnen", "Open scanner")],
            Plugin::Msra => vec![t("Client suchen", "Find client"), t("Konfigurieren", "Configure")],
            Plugin::ExternalLink => vec![t("Konfigurieren", "Configure")],
        };
        out.push((tk(p.key()).to_string(), items));
    }
    if out.is_empty() {
        out.push((t("Keine Plugins aktiviert", "No plugins enabled").to_string(), Vec::new()));
    }
    out.push((t("Plugins verwalten...", "Manage plugins...").to_string(), Vec::new()));
    out
}

/// Menü "Plugins"
pub fn menu(app: &mut App, ui: &mut Ui) {
    // Importe in die gemeinsame Datenbank nur Administratoren, in den eigenen Bereich jede Rolle;
    // ohne Bereich erklärt `may_open_import` beim Klick, wie es einen gibt
    let edit = !app.read_only() && app.db.file().is_some();
    let mut any = false;
    for p in Plugin::ALL {
        if !enabled(app, p) {
            continue;
        }
        any = true;
        frameject::menu::submenu(ui, glyph_of(p), tk(p.key()), true, |ui| {
            ui.set_min_width(170.0);
            match p {
                Plugin::AdImport => {
                    if mi_enabled(ui, Glyph::Connect, t("Assistent starten", "Start wizard"), edit) {
                        ad_import::open(app, None);
                    }
                }
                Plugin::RdpImport => {
                    if mi_enabled(ui, Glyph::Connect, t("Assistent starten", "Start wizard"), edit) {
                        rdp_import::open(app, None);
                    }
                }
                Plugin::RdmImport => {
                    if mi_enabled(ui, Glyph::Connect, t("Assistent starten", "Start wizard"), edit) {
                        rdm_import::open(app, None);
                    }
                }
                Plugin::PortScanner => {
                    if mi_enabled(ui, Glyph::Search, t("Scanner Öffnen", "Open scanner"), true) {
                        app.open_tab(Box::new(crate::tabs::portscan::PortScanTab::new()));
                    }
                }
                Plugin::Msra => {
                    if mi_enabled(ui, Glyph::Search, t("Client suchen", "Find client"), true) {
                        msra::open_search(app);
                    }
                    if mi_enabled(ui, Glyph::Wrench, t("Konfigurieren", "Configure"), true) {
                        msra::open_config(app);
                    }
                }
                Plugin::ExternalLink => {
                    if mi_enabled(ui, Glyph::Wrench, t("Konfigurieren", "Configure"), true) {
                        extlink::open_config(app);
                    }
                }
            }
        });
    }
    if !any {
        mi_enabled(ui, Glyph::Plugin, t("Keine Plugins aktiviert", "No plugins enabled"), false);
    }
    // Verwalten steht immer unten (Konfiguration hat keinen eigenen Eintrag mehr)
    ui.separator();
    if mi_enabled(ui, Glyph::Wrench, t("Plugins verwalten...", "Manage plugins..."), true) {
        crate::dialogs::plugins::open(app);
    }
}

/// Zusätzliche Werkzeugleisten-Knöpfe aktiver Plugins.
pub fn toolbar(app: &mut App, ui: &mut Ui, style: frameject::toolbar::Style) {
    use frameject::toolbar::button;
    if enabled(app, Plugin::PortScanner) && button(ui, Glyph::Search, "Port Scanner", false, style).clicked() {
        app.open_tab(Box::new(crate::tabs::portscan::PortScanTab::new()));
    }
    if enabled(app, Plugin::Msra)
        && button(ui, Glyph::Help, t("Client suchen", "Find client"), false, style)
            .on_hover_text(tk(Plugin::Msra.key()))
            .clicked()
    {
        msra::open_search(app);
    }
    if enabled(app, Plugin::ExternalLink) {
        for link in extlink::load_links(app) {
            let r = button(ui, Glyph::AppWindow, &link.name, false, style);
            let tip = if link.args.is_empty() { link.path.clone() } else { format!("{} {}", link.path, link.args) };
            if r.on_hover_text(tip).clicked() {
                extlink::run(app, &link);
            }
        }
    }
}

/// Zusätzliche Einträge im Verbindungs-Kontextmenü (unter "Weiteres").
pub fn conn_menu(app: &mut App, ui: &mut Ui, c: &Connection) {
    if !enabled(app, Plugin::Msra) {
        return;
    }
    ui.separator();
    let host = crate::target::host_of(&c.target);
    if mi_enabled(ui, Glyph::Help, t("Remoteunterstützung anbieten", "Offer remote assistance"), !host.is_empty()) {
        let target = if app.cfg_bool(msra::KEY_NETBIOS) { netbios_of(&host) } else { host };
        msra::offer(app, &target);
    }
}

/// Zusätzliche Einträge im Ordner-Kontextmenü.
pub fn folder_menu(app: &mut App, ui: &mut Ui, folder: &str) {
    let ad = enabled(app, Plugin::AdImport);
    let rdp = enabled(app, Plugin::RdpImport);
    let rdm = enabled(app, Plugin::RdmImport);
    if !ad && !rdp && !rdm {
        return;
    }
    ui.separator();
    // Importiert wird in diesen Ordner, in die gemeinsame Datenbank nur von Administratoren, in
    // den eigenen persönlichen Bereich von jeder Rolle
    let edit = may_import_into(app, folder);
    if ad && mi_enabled(ui, glyph_of(Plugin::AdImport), t("Active Directory Import...", "Active Directory import..."), edit) {
        ad_import::open(app, Some(folder.to_string()));
    }
    if rdp && mi_enabled(ui, glyph_of(Plugin::RdpImport), t("RDP Dateien importieren...", "Import RDP files..."), edit) {
        rdp_import::open(app, Some(folder.to_string()));
    }
    if rdm && mi_enabled(ui, glyph_of(Plugin::RdmImport), t("RDM Export importieren...", "Import RDM export..."), edit) {
        rdm_import::open(app, Some(folder.to_string()));
    }
}

// ---------------------------------------------------------------------------
// Gemeinsame Helfer der Plugins

/// Kurzname (NetBIOS) aus einem FQDN; IP-Adressen bleiben unverändert.
pub(crate) fn netbios_of(host: &str) -> String {
    if host.parse::<std::net::IpAddr>().is_ok() {
        return host.to_string();
    }
    host.split('.').next().unwrap_or(host).to_string()
}

/// Darf das Konto einen Import-Assistenten öffnen? Administratoren immer, alle anderen nur mit
/// offenem eigenem persönlichem Bereich; sonst kommt der Hinweis, wie es einen bekommt.
pub(crate) fn may_open_import(app: &mut App) -> bool {
    // Ohne Verbindung zum Server ist ohnehin alles nur lesend (Menüeinträge ausgegraut)
    if app.read_only() || app.db.file().is_none() {
        return false;
    }
    if app.is_admin() || app.personal.is_some() {
        return true;
    }
    let text = match app.db.file().map(|f| f.personal_state()) {
        // Gesperrt: erst wiederherstellen (oder, ohne Weg zurück, verwerfen), Menüpfad wie bei der Anmeldung
        Some(crate::dbfile::personal::PersonalState::Locked { recoverable, .. }) => crate::dialogs::personal::locked_note(recoverable),
        _ => tf(
            "Ohne Administratorrechte importierst du in deinen persönlichen Bereich. Lege zuerst über Sicherheit > {} einen an.",
            "Without administrator rights you import into your personal area. First create one via Security > {}.",
            &[crate::dialogs::personal::label_create()],
        ),
    };
    app.error(t("Persönlicher Bereich", "Personal area"), &text);
    false
}

/// Ist `folder` ein Ziel für Importe? Für Administratoren jeder Ordner, in dem sie ändern dürfen,
/// für alle anderen nur der eigene persönliche Bereich und Ordner darin.
pub(crate) fn may_import_into(app: &App, folder: &str) -> bool {
    app.can_edit_in(folder) && (app.is_admin() || app.in_personal(folder))
}

/// Prüft den gewählten Zielordner vor dem Import; `Err` mit dem Text der Fehlermeldung.
pub(crate) fn check_target(app: &App, folder: &str) -> Result<(), String> {
    if !app.can_edit_in(folder) {
        return Err(crate::dbfile::rings::read_only());
    }
    if !may_import_into(app, folder) {
        return Err(t(
            "In die gemeinsame Datenbank importieren nur Administratoren. Wähle deinen persönlichen Bereich oder einen Ordner darin.",
            "Only administrators import into the shared database. Select your personal area or a folder in it.",
        )
        .to_string());
    }
    Ok(())
}

/// Zielordner der Importe: alle Ordner (ohne gelöschte), die `may_import_into` erlaubt, als
/// (Id, Pfad), sortiert nach Pfad, Wurzel zuerst.
pub(crate) fn folder_options(app: &App) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = app
        .folders
        .iter()
        .filter(|f| !f.deleted && may_import_into(app, &f.id))
        .map(|f| {
            let path: Vec<String> = app.ancestors(&f.id).iter().rev().map(|a| a.name.clone()).collect();
            (f.id.clone(), path.join(" / "))
        })
        .collect();
    v.sort_by(|a, b| {
        let ra = same_id(&a.0, ROOT_FOLDER);
        let rb = same_id(&b.0, ROOT_FOLDER);
        rb.cmp(&ra).then_with(|| crate::app::natural_cmp(&a.1, &b.1))
    });
    v
}

/// Ergebnis eines `save_*` in einem gemeinsamen Vorgang: den Text des Fehlers liefert `App::grouped`.
pub(crate) fn saved(ok: bool) -> Result<(), String> {
    ok.then_some(()).ok_or_else(|| t("Speichern fehlgeschlagen", "Saving failed").to_string())
}

/// Ein Import ist gescheitert und zurückgenommen: ins Protokoll des Assistenten und ins Logbuch.
pub(crate) fn import_failed(app: &mut App, log: &mut Vec<String>, name: &str, source: &str, e: &str) {
    let text = tf("Import fehlgeschlagen, es wurde nichts übernommen: {}", "Import failed, nothing was imported: {}", &[e]);
    app.log("Error", &format!("{name} -> {text}"), source);
    log.push(text);
}

/// Startet eine Arbeit im Hintergrund; das Ergebnis kommt über den Kanal, danach Neuzeichnen.
pub(crate) fn spawn<T: Send + 'static>(ctx: &egui::Context, f: impl FnOnce() -> T + Send + 'static) -> std::sync::mpsc::Receiver<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let r = f();
        let _ = tx.send(r);
        ctx.request_repaint();
    });
    rx
}

/// Text als PowerShell-Literal in einfachen Anführungszeichen.
pub(crate) fn ps_quote(s: &str) -> String {
    let mut out = String::from("'");
    for ch in s.chars() {
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(ch);
        }
        out.push(ch);
    }
    out.push('\'');
    out
}

/// Länger wartet das Programm auf keine PowerShell; eine große Domäne braucht für alle Computer Minuten
const PS_LIMIT: Duration = Duration::from_secs(300);

/// Startet `cmd` und wartet höchstens `limit` auf das Ende. Danach wird der Prozess beendet und es
/// kommt ein Fehler. Eingaben bekommt er keine.
pub(crate) fn output_within(cmd: &mut std::process::Command, limit: Duration) -> Result<std::process::Output, String> {
    use std::io::Read;
    use std::process::Stdio;
    fn collect(r: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        })
    }
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let (out, err) = (collect(child.stdout.take()), collect(child.stderr.take()));
    let until = Instant::now() + limit;
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            return Err(tf("keine Antwort nach {} Sekunden, abgebrochen", "no answer after {} seconds, aborted", &[&limit.as_secs().to_string()]));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Ok(std::process::Output { status, stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default() })
}

/// Führt ein PowerShell-Skript unsichtbar aus und liefert die Standardausgabe (UTF-8).
pub(crate) fn powershell(script: &str) -> Result<String, String> {
    powershell_env(script, &[])
}

/// Wie `powershell`, mit Umgebungsvariablen für den Prozess. Kennwörter gehören hierher: Befehlszeile
/// und Skripttext stehen im Klartext in Prozesslisten und im Ereignisprotokoll.
pub(crate) fn powershell_env(script: &str, env: &[(&str, &str)]) -> Result<String, String> {
    use base64::Engine;
    // Fehler als Klartext mit Kennung auf stdout (stderr käme als CLIXML in OEM-Codepage)
    let full = format!(
        "$ErrorActionPreference='Stop'\n$ProgressPreference='SilentlyContinue'\n[Console]::OutputEncoding=[Text.Encoding]::UTF8\n\
         try {{\n{script}\n}} catch {{ $m = $_.Exception; while ($m.InnerException) {{ $m = $m.InnerException }}; [Console]::Out.Write('{ERR_MARK}' + $m.Message); exit 1 }}"
    );
    let utf16: Vec<u8> = full.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let enc = base64::engine::general_purpose::STANDARD.encode(utf16);
    let mut cmd = std::process::Command::new(crate::winutil::system_file("WindowsPowerShell\\v1.0\\powershell.exe"));
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &enc]);
    cmd.envs(env.iter().copied());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = output_within(&mut cmd, PS_LIMIT).map_err(|e| format!("PowerShell: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim_start_matches('\u{feff}').trim().to_string();
    if out.status.success() {
        return Ok(stdout);
    }
    if let Some(i) = stdout.find(ERR_MARK) {
        let msg = stdout[i + ERR_MARK.len()..].trim().to_string();
        if !msg.is_empty() {
            return Err(msg);
        }
    }
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    Err(clean_ps_error(&err))
}

const ERR_MARK: &str = "##RDPM-ERR##";

/// Erste aussagekräftige Zeile einer PowerShell-Fehlermeldung.
fn clean_ps_error(err: &str) -> String {
    // Fehlertext steht bei .NET-Ausnahmen in Anführungszeichen hinter dem Doppelpunkt
    // CLIXML: Text der Fehlerzeilen <S S="Error">...</S>
    let plain: String = if err.contains("<Objs") {
        err.split("<S S=\"Error\">")
            .skip(1)
            .filter_map(|p| p.split("</S>").next())
            .collect::<Vec<_>>()
            .join("")
            .replace("_x000D_", "")
            .replace("_x000A_", "\n")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    } else {
        err.to_string()
    };
    let first = plain.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("").to_string();
    let msg = match (first.find(": \""), first.rfind('"')) {
        (Some(a), Some(b)) if b > a + 3 => first[a + 3..b].to_string(),
        _ => first,
    };
    if msg.is_empty() { t("Unbekannter Fehler", "Unknown error").to_string() } else { msg }
}

/// JSON-Ausgabe (Objekt oder Liste) als Liste von Objekten.
pub(crate) fn json_rows(s: &str) -> Vec<serde_json::Map<String, serde_json::Value>> {
    if s.trim().is_empty() {
        return Vec::new();
    }
    match serde_json::from_str::<serde_json::Value>(s) {
        Ok(serde_json::Value::Array(a)) => a.into_iter().filter_map(|v| v.as_object().cloned()).collect(),
        Ok(serde_json::Value::Object(o)) => vec![o],
        _ => Vec::new(),
    }
}

pub(crate) fn jstr(m: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    match m.get(key) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

/// Ergebnis eines Assistentenfensters in einem Frame.
#[derive(Default)]
pub(crate) struct WizardOut {
    pub back: bool,
    pub close: bool,
}

/// Rahmen der Import-Assistenten: dunkle Kopfzeile mit Zurück-Pfeil,
/// Symbol und Titel, weiße Seite mit blauer Überschrift, graue Fußzeile.
#[allow(clippy::too_many_arguments)]
pub(crate) fn wizard(
    ctx: &egui::Context,
    pal: &Palette,
    id: &str,
    title: &str,
    glyph: Glyph,
    can_back: bool,
    heading: &str,
    body: impl FnOnce(&mut Ui),
    footer: impl FnOnce(&mut Ui),
) -> WizardOut {
    let mut out = WizardOut::default();
    let size = vec2(540.0, 500.0);
    let screen = ctx.content_rect();
    let frame = egui::Frame::window(&ctx.global_style()).inner_margin(egui::Margin::ZERO).fill(pal.tree_bg);
    let popup = egui::Popup::is_any_open(ctx);
    let count = crate::ui_util::dialog_count(ctx);
    let win = egui::Window::new(title)
        .id(egui::Id::unique(id))
        .title_bar(false)
        .collapsible(false)
        .resizable(true)
        .default_size(size)
        .default_pos(screen.center() - size / 2.0)
        .min_size(vec2(440.0, 400.0))
        .frame(frame)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let total = ui.available_size();
            // Kopfzeile
            let (head, _) = ui.allocate_exact_size(vec2(total.x, 36.0), Sense::hover());
            let (cap_bg, cap_fg) = crate::ui_util::caption_colors(pal);
            ui.painter().add(frameject::theme::bar_rounded(head, frameject::look::RADIUS_WINDOW, cap_bg, pal));
            let back_r = Rect::from_min_size(pos2(head.left() + 6.0, head.top() + 6.0), vec2(24.0, 24.0));
            let back = ui.interact(back_r, egui::Id::unique((id, "back")), if can_back { Sense::click() } else { Sense::hover() });
            back.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, can_back, t("Zurück", "Back")));
            let arrow_col = if can_back { cap_fg } else { cap_fg.gamma_multiply(0.45) };
            let c = back_r.center();
            let st = Stroke::new(1.6, arrow_col);
            ui.painter().line_segment([c + vec2(-6.0, 0.0), c + vec2(6.0, 0.0)], st);
            ui.painter().line_segment([c + vec2(-6.0, 0.0), c + vec2(-1.0, -5.0)], st);
            ui.painter().line_segment([c + vec2(-6.0, 0.0), c + vec2(-1.0, 5.0)], st);
            if can_back && back.clicked() {
                out.back = true;
            }
            icons::paint(ui.painter(), Rect::from_min_size(pos2(head.left() + 36.0, head.top() + 10.0), vec2(16.0, 16.0)), glyph, crate::ui_util::bright(cap_fg));
            ui.painter().text(pos2(head.left() + 58.0, head.center().y), Align2::LEFT_CENTER, title, egui::FontId::proportional(12.0), cap_fg);
            let close_r = Rect::from_min_size(pos2(head.right() - 34.0, head.top() + 4.0), vec2(28.0, 28.0));
            let close = ui.interact(close_r, egui::Id::unique((id, "close")), Sense::click());
            crate::ui_util::name_button(&close, t("Fenster schließen", "Close window"));
            if close.hovered() {
                ui.painter().rect_filled(close_r, 2.0, Color32::from_rgb(0xc4, 0x2b, 0x1c));
            }
            let cc = close_r.center();
            let xs = Stroke::new(1.0, if close.hovered() { Color32::WHITE } else { cap_fg });
            ui.painter().line_segment([cc + vec2(-5.0, -5.0), cc + vec2(5.0, 5.0)], xs);
            ui.painter().line_segment([cc + vec2(-5.0, 5.0), cc + vec2(5.0, -5.0)], xs);
            if close.clicked() {
                out.close = true;
            }
            // Seite
            // Kopfzeile 36, Trennlinie 1, Fußzeile 44: fehlt ein Posten in der Rechnung, wächst
            // das Fenster Bild für Bild um genau diesen Betrag
            let footer_h = 44.0;
            let body_h = (total.y - 36.0 - 1.0 - footer_h).max(260.0);
            egui::Frame::new().fill(pal.tree_bg).inner_margin(egui::Margin { left: 40, right: 22, top: 18, bottom: 10 }).show(ui, |ui| {
                ui.set_width(total.x - 62.0);
                ui.set_height(body_h - 28.0);
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.label(egui::RichText::new(heading).size(17.0).color(pal.label_blue));
                ui.add_space(18.0);
                ui.indent((id, "body"), |ui| body(ui));
            });
            // Fußzeile
            let (sep, _) = ui.allocate_exact_size(vec2(total.x, 1.0), Sense::hover());
            ui.painter().rect_filled(sep, 0.0, pal.grid_line);
            egui::Frame::new().fill(pal.panel).corner_radius(egui::CornerRadius { nw: 0, ne: 0, sw: frameject::look::RADIUS_WINDOW, se: frameject::look::RADIUS_WINDOW }).inner_margin(egui::Margin { left: 10, right: 10, top: 10, bottom: 10 }).show(ui, |ui| {
                ui.set_width(total.x - 20.0);
                // Knöpfe sind 22 hoch, die Rechnung oben braucht 24
                ui.set_min_height(24.0);
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), footer);
            });
        });
    // Liegt eine Meldung davor, gilt Esc nicht dem Assistenten dahinter
    if let Some(w) = win {
        let me = w.response.layer_id;
        out.close |= crate::ui_util::escape_closes(ctx, me, popup);
        crate::ui_util::note_dialog(ctx, me, count);
    }
    out
}

/// Fußzeile der Assistenten: Hauptaktion (Weiter, Importieren, Fertig) links, Abbrechen ganz
/// rechts, beide mit Symbol wie in den übrigen Dialogen. Rückgabe (Hauptaktion, Abbrechen) geklickt.
pub(crate) fn wizard_buttons(ui: &mut Ui, main: &str, main_on: bool, cancel_on: bool) -> (bool, bool) {
    let r = crate::ui_util::button_group(ui, &[(&Glyph::Save, main, main_on), (&Glyph::Cancel, t("Abbrechen", "Cancel"), cancel_on)]);
    let main = crate::ui_util::why(r[0].clone(), (!main_on).then(|| t("Der Import läuft noch.", "The import is still running.")));
    (main.clicked(), r[1].clicked())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ein unbekannter Eintrag in der Plugin-Liste einer bestehenden
    /// Datenbank stört nicht: kein Menüeintrag, die übrigen Plugins wirken weiter, der Dialog
    /// Plugins verwalten öffnet sich.
    #[test]
    fn unknown_entry_is_ignored() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-plugins-{}-unbekannt", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        app.db.set_enabled_plugins(&["Unbekannt".into(), Plugin::Msra.file().into()]);
        // Zwischenspeicher je Frame neu füllen lassen
        app.frame_no = u64::MAX - 1;
        let names: Vec<String> = menu_labels(&app).into_iter().map(|(l, _)| l).collect();
        assert_eq!(names, [tk(Plugin::Msra.key()), t("Plugins verwalten...", "Manage plugins...")]);
        assert_eq!(Plugin::ALL.iter().filter(|p| enabled(&app, **p)).count(), 1, "nur MSRA aktiv");
        crate::dialogs::plugins::open(&mut app);
        assert_eq!(app.dialogs.len() + app.new_dialogs.len(), 1, "Dialog Plugins verwalten");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Esc schließt zuerst die Meldung vor dem Assistenten, dann erst ihn.
    #[test]
    fn escape_behind_message_keeps_wizard() {
        let (_g, mut app) = crate::testutil::demo_app("wizard-esc", None);
        let ctx = egui::Context::default();
        let mut frame = |app: &mut App, esc: bool| {
            let mut input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))), ..Default::default() };
            if esc {
                input.events.push(egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
            }
            let mut out = ctx.run_ui(input, |ui| app.run_dialogs(ui.ctx()));
            out.textures_delta.clear();
        };
        rdp_import::open(&mut app, None);
        for _ in 0..3 {
            frame(&mut app, false);
        }
        app.error("Titel", "Text");
        for _ in 0..3 {
            frame(&mut app, false);
        }
        assert_eq!(app.dialogs.len(), 2, "Assistent und Meldung");
        frame(&mut app, true);
        assert_eq!(app.dialogs.len(), 1, "Esc schließt nur die Meldung");
        assert!(!app.dialogs[0].is_message("Titel", "Text"), "der Assistent dahinter bleibt");
        for _ in 0..3 {
            frame(&mut app, false);
        }
        frame(&mut app, true);
        assert!(app.dialogs.is_empty(), "ohne Meldung schließt Esc ihn");
    }

    /// Ein hängender Prozess wird nach der Zeitgrenze beendet, einer mit viel Ausgabe läuft durch.
    #[test]
    fn output_within_stops_hanging_process() {
        let t0 = Instant::now();
        let e = output_within(std::process::Command::new("ping.exe").args(["-n", "30", "127.0.0.1"]), Duration::from_secs(1)).unwrap_err();
        assert!(t0.elapsed() < Duration::from_secs(10), "{e}");
        let o = output_within(std::process::Command::new("cmd.exe").args(["/c", "for /L %i in (1,1,3000) do @echo 0123456789012345678901234567890123456789"]), Duration::from_secs(300)).unwrap();
        assert!(o.status.success() && o.stdout.len() > 100_000, "{}", o.stdout.len());
    }
}

/// Rand und Innenabstand von `checked_list`/`plain_list` zusammen, oben und unten
const LIST_FRAME: f32 = 10.0;

/// Liste mit Häkchen in einem Rahmen (CheckedListBox). `height` ist die Höhe samt Rahmen: mit
/// `ui.available_height()` gerechnet wüchse der Assistent sonst Bild für Bild um den Rahmen.
pub(crate) fn checked_list(ui: &mut Ui, pal: &Palette, id: &str, height: f32, items: &mut [(String, bool)]) {
    let height = (height - LIST_FRAME).max(40.0);
    egui::Frame::new().fill(pal.input_bg).stroke(Stroke::new(1.0, pal.border)).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::vertical().id_salt(id).max_height(height).min_scrolled_height(height).auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for (label, on) in items.iter_mut() {
                ui.checkbox(on, label.as_str());
            }
        });
    });
}

/// Einfache Liste ohne Häkchen (ListBox) für Protokoll- oder Namenslisten; `height` samt Rahmen.
pub(crate) fn plain_list(ui: &mut Ui, pal: &Palette, id: &str, height: f32, items: &[String], stick_bottom: bool) {
    let height = (height - LIST_FRAME).max(40.0);
    egui::Frame::new().fill(pal.input_bg).stroke(Stroke::new(1.0, pal.border)).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::vertical().id_salt(id).max_height(height).min_scrolled_height(height).auto_shrink([false, false]).stick_to_bottom(stick_bottom).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for s in items {
                ui.label(s.as_str());
            }
        });
    });
}
