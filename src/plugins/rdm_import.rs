//! Plugin "Devolutions RDM Import (*.json)": Assistent Datei laden > Ziel wählen > Import.
//! Liest einen JSON-Export aus Remote Desktop Manager (`{"Connections": [...]}`) und übernimmt
//! Ordner (ConnectionType 25, Pfad in `Group`, Ebenen mit `\` getrennt; steht ein Eintrag in mehreren
//! Ordnern, trennt `;` sie, dann zählt der erste), RDP (1, Host in `Url`)
//! und Webseiten (5, `WebBrowserUrl`). Benutzer und Kennwörter nicht; alles andere wird übersprungen
//! und am Ende aufgelistet. Ein erneuter Import legt nichts doppelt an: vorhandene Ordner gleichen
//! Namens werden benutzt, eine Verbindung mit gleichem Namen und Ziel im selben Ordner bleibt.

use super::{saved, wizard, wizard_buttons};
use crate::app::{App, DialogView};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::model::{Connection, Folder, ProtoSettings, Protocol, SettingProfile, WebSettings, ROOT_FOLDER};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Was aus der Datei übernommen wird.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Plan {
    /// Ordnerpfade unterhalb des Zielordners, Eltern vor Kindern, mit Farbe aus `ImageName`
    pub folders: Vec<(Vec<String>, Option<[u8; 3]>)>,
    pub conns: Vec<Entry>,
    /// Übersprungene Einträge: "Name (Art)"
    pub skipped: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Entry {
    pub path: Vec<String>,
    pub name: String,
    pub kind: Kind,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Kind {
    Rdp { host: String },
    Web { url: String, ignore_cert: bool, private: bool, embedded: bool },
}

/// `Group` "A\B" -> ["A", "B"], "A\B;C" -> ["A", "B"]
fn split_path(group: &str) -> Vec<String> {
    let first = group.split(';').find(|s| !s.trim().is_empty()).unwrap_or("");
    first.split('\\').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// Farbname aus `ImageName` ("[Green]") auf die nächste Grundfarbe; `None` = gelber Standardordner.
/// Die Namen sind die Farben, die RDM für Ordner anbietet, soweit bekannt; unbekannte bleiben gelb.
fn rdm_color(image: &str) -> Option<[u8; 3]> {
    let name = image.trim().strip_prefix('[')?.strip_suffix(']')?.trim().to_ascii_lowercase();
    Some(match name.as_str() {
        "black" => [0, 0, 0],
        "blue" => [0, 0, 255],
        "brown" => [128, 64, 0],
        "forest" => [0, 64, 0],
        "gray" | "grey" => [128, 128, 128],
        "green" => [0, 128, 0],
        "navy" => [0, 0, 128],
        "orange" => [255, 128, 0],
        "pink" => [255, 128, 192],
        "purple" => [128, 0, 128],
        "red" => [255, 0, 0],
        "royal" => [0, 0, 160],
        "teal" => [0, 128, 128],
        "white" => [255, 255, 255],
        _ => return None,
    })
}

/// Liest den Export. Fehler: kein JSON oder keine Liste `Connections`.
pub(crate) fn parse(text: &str) -> Result<Plan, String> {
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| tf("Die Datei ist kein gültiges JSON: {}", "The file is not valid JSON: {}", &[&e.to_string()]))?;
    let list = v["Connections"].as_array().ok_or_else(|| t("Die Datei enthält keine Liste \"Connections\" (kein Export aus Remote Desktop Manager?).", "The file has no \"Connections\" list (not a Remote Desktop Manager export?).").to_string())?;
    let mut plan = Plan::default();
    let add_folder = |plan: &mut Plan, path: &[String], color: Option<[u8; 3]>| {
        // Alle Ebenen bis dorthin, damit Eltern immer vor Kindern stehen
        for n in 1..=path.len() {
            let p = path[..n].to_vec();
            let c = if n == path.len() { color } else { None };
            match plan.folders.iter_mut().find(|(q, _)| same_path(q, &p)) {
                Some(e) => {
                    if c.is_some() {
                        e.1 = c;
                    }
                }
                None => plan.folders.push((p, c)),
            }
        }
    };
    for e in list {
        let s = |k: &str| e[k].as_str().unwrap_or("").trim().to_string();
        let name = s("Name");
        let path = split_path(&s("Group"));
        match e["ConnectionType"].as_i64().unwrap_or(-1) {
            25 => {
                let path = if path.is_empty() { split_path(&name) } else { path };
                add_folder(&mut plan, &path, rdm_color(&s("ImageName")));
            }
            1 => {
                add_folder(&mut plan, &path, None);
                plan.conns.push(Entry { path, name, kind: Kind::Rdp { host: s("Url") } });
            }
            5 => {
                add_folder(&mut plan, &path, None);
                let web = &e["Web"];
                plan.conns.push(Entry {
                    path,
                    name,
                    kind: Kind::Web {
                        url: s("WebBrowserUrl"),
                        ignore_cert: web["IgnoreCertificateErrors"].as_bool().unwrap_or(false),
                        // 1 = privates Fenster (InPrivate); 0 und anderes = wie eingestellt
                        private: web["PrivateSessionMode"].as_i64() == Some(1),
                        embedded: e["OpenEmbedded"].as_bool().unwrap_or(true),
                    },
                });
            }
            other => {
                let kind = match other {
                    2 => "SSH".to_string(),
                    9 => "FTP/SCP".to_string(),
                    _ => tf("Typ {}", "type {}", &[&other.to_string()]),
                };
                plan.skipped.push(format!("{} ({kind})", if name.is_empty() { "?" } else { &name }));
            }
        }
    }
    plan.folders.sort_by_key(|(p, _)| p.len());
    Ok(plan)
}

fn same_path(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y) || x.to_lowercase() == y.to_lowercase())
}

/// Ergebnis eines Imports
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Done {
    pub folders_new: usize,
    pub conns_new: usize,
    pub conns_existing: usize,
}

/// Legt den Plan unter `target` in einem Vorgang an: scheitert etwas, bleibt nichts davon. Schreibt
/// Zeilen ins Protokoll `log`, wenn es gelungen ist.
pub(crate) fn import(app: &mut App, target: &str, plan: &Plan, log: &mut Vec<String>) -> Result<Done, String> {
    let mut lines = Vec::new();
    let done = app.grouped(|app| fill(app, target, plan, &mut lines))?;
    log.append(&mut lines);
    Ok(done)
}

fn fill(app: &mut App, target: &str, plan: &Plan, log: &mut Vec<String>) -> Result<Done, crate::fault::Fault> {
    let mut done = Done::default();
    let mut ids: Vec<(Vec<String>, String)> = Vec::new();
    let parent_of = |ids: &[(Vec<String>, String)], path: &[String]| -> String {
        if path.is_empty() {
            return target.to_string();
        }
        ids.iter().find(|(p, _)| same_path(p, path)).map(|(_, id)| id.clone()).unwrap_or_else(|| target.to_string())
    };
    for (path, color) in &plan.folders {
        let Some(name) = path.last() else { continue };
        let parent = parent_of(&ids, &path[..path.len() - 1]);
        let lower = name.to_lowercase();
        let existing = app.folders.iter().find(|f| !f.deleted && crate::model::same_id(&f.parent, &parent) && f.name.to_lowercase() == lower).map(|f| f.id.clone());
        let id = match existing {
            Some(id) => id,
            None => {
                let mut f = Folder::new(&parent, name);
                if let Some(c) = color {
                    f.icon = crate::icons::folder_color_id(*c);
                }
                let id = f.id.clone();
                saved(app.save_folder(f))?;
                log.push(tf("Ordner angelegt -> {}", "Folder created -> {}", &[&path.join("\\")]));
                done.folders_new += 1;
                id
            }
        };
        ids.push((path.clone(), id));
    }
    for e in &plan.conns {
        let folder = parent_of(&ids, &e.path);
        let (protocol, target_str) = match &e.kind {
            Kind::Rdp { host } => (Protocol::Rdp, host.clone()),
            Kind::Web { url, .. } => (Protocol::Web, url.clone()),
        };
        let exists = app.conns.iter().any(|c| !c.deleted && crate::model::same_id(&c.parent, &folder) && c.protocol == protocol && c.name.eq_ignore_ascii_case(&e.name) && c.target.eq_ignore_ascii_case(&target_str));
        if exists {
            log.push(tf("Schon vorhanden -> {}", "Already there -> {}", &[&e.name]));
            done.conns_existing += 1;
            continue;
        }
        let mut c = Connection::new(&folder, protocol);
        c.name = e.name.clone();
        c.target = target_str;
        if let Kind::Web { ignore_cert, private, embedded, .. } = e.kind {
            let base = match app.inherited_settings(&folder, Protocol::Web) {
                Some(ProtoSettings::Web(w)) => w,
                _ => WebSettings::default(),
            };
            let mut w = base.clone();
            w.ignore_cert_errors = ignore_cert;
            w.private_mode = w.private_mode || private;
            if !embedded {
                w.display = 1;
            }
            // Eigene Einstellungen nur, wenn sie vom Geerbten abweichen
            if w != base {
                let mut p = SettingProfile::new(Protocol::Web, false);
                p.data = ProtoSettings::Web(w);
                p.scope = folder.clone();
                c.setting = Some(p.id.clone());
                saved(app.save_profile(p))?;
            }
        }
        saved(app.save_conn(c))?;
        log.push(tf("Verbindung angelegt -> {}", "Connection created -> {}", &[&e.name]));
        done.conns_new += 1;
    }
    Ok(done)
}

/// Foto (REMOTEJECT_DIALOG=rdmimport): Assistent mit der Datei aus `REMOTEJECT_RDM_FILE`, falls gesetzt.
pub fn demo(app: &mut App) {
    let mut w = RdmImport::new(None);
    if let Ok(p) = std::env::var("REMOTEJECT_RDM_FILE") {
        w.load(PathBuf::from(p));
    }
    app.open_dialog(Box::new(w));
}

/// Für Tests: Assistent auf Seite `page` mit dem Plan aus `text` (Seite 2 mit vollem Protokoll).
#[cfg(test)]
pub(crate) fn open_at(app: &mut App, text: &str, page: u8) {
    let mut w = RdmImport::new(Some(ROOT_FOLDER.to_string()));
    w.plan = Some(parse(text).unwrap());
    w.page = page;
    if page == 2 {
        w.log = (0..60).map(|i| format!("Zeile {i}")).collect();
    }
    app.open_dialog(Box::new(w));
}

#[cfg(test)]
pub(crate) const TEST_SAMPLE: &str = tests::SAMPLE;

/// Assistent öffnen; `folder` wird als Zielordner vorgewählt.
/// In die gemeinsame Datenbank importieren nur Administratoren, in den eigenen persönlichen
/// Bereich jede Rolle (`super::may_open_import`).
pub fn open(app: &mut App, folder: Option<String>) {
    if !super::may_open_import(app) {
        return;
    }
    let folder = folder.filter(|f| super::may_import_into(app, f));
    app.open_dialog(Box::new(RdmImport::new(folder)));
}

struct RdmImport {
    id: String,
    page: u8,
    file: Option<PathBuf>,
    plan: Option<Plan>,
    error: String,
    folder: Option<String>,
    log: Vec<String>,
}

impl RdmImport {
    fn new(folder: Option<String>) -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        RdmImport { id: format!("rdm_import_{n}"), page: 0, file: None, plan: None, error: String::new(), folder, log: Vec::new() }
    }

    fn load(&mut self, p: PathBuf) {
        self.plan = None;
        self.error.clear();
        match std::fs::read(&p) {
            Err(e) => self.error = tf("Datei nicht lesbar: {}", "File not readable: {}", &[&e.to_string()]),
            Ok(b) => match parse(&String::from_utf8_lossy(&b)) {
                Ok(plan) => self.plan = Some(plan),
                Err(e) => self.error = e,
            },
        }
        self.file = Some(p);
    }

    /// Zusammenfassung des Plans für die Liste auf Seite 1
    fn summary(plan: &Plan) -> Vec<String> {
        let mut v = Vec::new();
        for (p, _) in &plan.folders {
            v.push(format!("{} {}", t("Ordner", "Folder"), p.join("\\")));
        }
        for e in &plan.conns {
            let kind = match e.kind {
                Kind::Rdp { .. } => "RDP",
                Kind::Web { .. } => "Web",
            };
            let path = if e.path.is_empty() { String::new() } else { format!("{}\\", e.path.join("\\")) };
            v.push(format!("{kind}  {path}{}", e.name));
        }
        v
    }

    fn page_file(&mut self, ui: &mut egui::Ui, app: &App) {
        let pal = app.pal;
        ui.weak(t("Export aus Remote Desktop Manager als JSON. Benutzer und Kennwörter werden nicht übernommen.", "Export from Remote Desktop Manager as JSON. Users and passwords are not imported."));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button(t("Datei wählen", "Select file")).clicked() {
                if let Some(p) = rfd::FileDialog::new().add_filter(t("RDM Export (*.json)", "RDM export (*.json)"), &["json"]).pick_file() {
                    self.load(p);
                }
            }
            if let Some(f) = &self.file {
                ui.label(f.display().to_string());
            }
        });
        ui.add_space(6.0);
        if !self.error.is_empty() {
            ui.colored_label(pal.danger, &self.error);
        }
        if let Some(plan) = &self.plan {
            let web = plan.conns.iter().filter(|e| matches!(e.kind, Kind::Web { .. })).count();
            ui.label(tf(
                "{} Ordner, {} RDP, {} Web, {} übersprungen",
                "{} folders, {} RDP, {} web, {} skipped",
                &[&plan.folders.len().to_string(), &(plan.conns.len() - web).to_string(), &web.to_string(), &plan.skipped.len().to_string()],
            ));
            // Die Liste steht zuletzt und nimmt den Rest (Höhe samt Rahmen)
            let h = (ui.available_height() - 4.0).max(120.0);
            super::plain_list(ui, &pal, &format!("{}_plan", self.id), h, &Self::summary(plan), false);
        }
    }

    fn page_target(&mut self, ui: &mut egui::Ui, app: &App) {
        ui.label(t("Zielordner", "Target folder"));
        let mut opts: Vec<(Option<String>, String)> = vec![(None, String::new())];
        opts.extend(super::folder_options(app).into_iter().map(|(id, p)| (Some(id), p)));
        crate::ui_util::combo(ui, (self.id.as_str(), "folder"), ui.available_width().min(320.0), &mut self.folder, &opts);
        ui.add_space(8.0);
        ui.weak(t(
            "Die Ordner aus der Datei entstehen unter dem Zielordner. Vorhandene Ordner gleichen Namens werden benutzt, Verbindungen mit gleichem Namen und Ziel nicht doppelt angelegt.",
            "The folders from the file are created below the target folder. Existing folders with the same name are reused, connections with the same name and target are not created twice.",
        ));
    }

    fn page_log(&mut self, ui: &mut egui::Ui, app: &App) {
        let pal = app.pal;
        let h = (ui.available_height() - 4.0).max(150.0);
        super::plain_list(ui, &pal, &format!("{}_log", self.id), h, &self.log, true);
    }

    fn run(&mut self, app: &mut App) {
        let Some(plan) = &self.plan else { return };
        let target = self.folder.clone().unwrap_or_else(|| ROOT_FOLDER.to_string());
        let mut log = Vec::new();
        let d = match import(app, &target, plan, &mut log) {
            Ok(d) => d,
            Err(e) => {
                super::import_failed(app, &mut log, "RDM Import", "Remoteject.Plugin.RdmImport", &e);
                self.log = log;
                return;
            }
        };
        if !plan.skipped.is_empty() {
            log.push(tf("Übersprungen ({}):", "Skipped ({}):", &[&plan.skipped.len().to_string()]));
            for s in &plan.skipped {
                log.push(format!("  {s}"));
            }
        }
        log.push(tf(
            "Import abgeschlossen: {} Ordner und {} Verbindungen neu, {} schon vorhanden",
            "Import finished: {} folders and {} connections new, {} already there",
            &[&d.folders_new.to_string(), &d.conns_new.to_string(), &d.conns_existing.to_string()],
        ));
        app.log("Info", &format!("RDM Import -> {} {}, {} {}", d.folders_new, t("Ordner", "folders"), d.conns_new, t("Verbindungen", "connections")), "Remoteject.Plugin.RdmImport");
        self.log = log;
    }
}

impl DialogView for RdmImport {
    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if self.page == 0 {
            let dropped: Option<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).next());
            if let Some(p) = dropped {
                self.load(p);
            }
        }
        let pal = app.pal;
        let page = self.page;
        let heading = match page {
            0 => t("Datei laden", "Load file"),
            1 => t("Ziel wählen", "Select target"),
            _ => "Import",
        };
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
                "RDM-Import",
                Glyph::Open,
                page == 1,
                heading,
                |ui| match page {
                    0 => this.page_file(ui, app_ref),
                    1 => this.page_target(ui, app_ref),
                    _ => this.page_log(ui, app_ref),
                },
                |ui| {
                    let main = match page {
                        2 => t("Fertig", "Finish"),
                        1 => t("Importieren", "Import"),
                        _ => t("Weiter", "Next"),
                    };
                    let (go, stop) = wizard_buttons(ui, main, true, page < 2);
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
                0 => match &self.plan {
                    Some(p) if !p.folders.is_empty() || !p.conns.is_empty() => self.page = 1,
                    Some(_) => app.error(t("RDM-Import", "RDM import"), t("Die Datei enthält keine Ordner, RDP- oder Web-Verbindungen.", "The file contains no folders, RDP or web connections.")),
                    None => app.error(t("RDM-Import", "RDM import"), t("Bitte zuerst eine Exportdatei wählen.", "Please select an export file first.")),
                },
                1 => match &self.folder {
                    Some(f) if app.folder(f).is_some() => match super::check_target(app, f) {
                        Err(e) => app.error(t("Zielordner", "Target folder"), &e),
                        Ok(()) => {
                            self.run(app);
                            self.page = 2;
                        }
                    },
                    _ => app.error(t("Fehlende Informationen", "Missing information"), t("Es muss ein Ordner gewählt werden", "A folder must be selected")),
                },
                _ => {}
            }
        }
        if cancel || out.close {
            return false;
        }
        !finish
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Aufbau wie ein echter Export (RDM 2025.3), Inhalte erfunden.
    pub(super) const SAMPLE: &str = r#"{
      "Connections": [
        { "ConnectionType": 25, "Group": "Kunden", "Name": "Kunden", "ImageName": "[Green]", "GroupDetails": { "GroupType": 7 } },
        { "ConnectionType": 25, "Group": "Kunden\\Nord", "Name": "Nord", "ImageName": "[Forest]" },
        { "ConnectionType": 5, "ConnectionSubType": "Edge", "Group": "Kunden", "Name": "Portal", "OpenEmbedded": true,
          "WebBrowserUrl": "https://portal.example.invalid", "Web": { "IgnoreCertificateErrors": true, "PrivateSessionMode": 1, "UserNameControlId": "login" } },
        { "ConnectionType": 1, "Group": "Kunden\\Nord\\Server", "Name": "SRV01", "Url": "10.0.0.10", "ScreenSize": 16 },
        { "ConnectionType": 1, "Name": "Ohne Ordner", "Url": "srv02.example.invalid:3390" },
        { "ConnectionType": 5, "Name": "Router", "WebBrowserUrl": "https://192.0.2.1", "Web": { "IgnoreCertificateErrors": false } },
        { "ConnectionType": 9, "Name": "Dateien", "Ftp": { "Host": "10.0.0.11" } },
        { "ConnectionType": 77, "Name": "Exot" }
      ],
      "DatabaseID": "00000000-0000-0000-0000-000000000000",
      "Version": 2
    }"#;

    fn path(s: &str) -> Vec<String> {
        split_path(s)
    }

    #[test]
    fn parse_sample() {
        let p = parse(SAMPLE).unwrap();
        assert_eq!(
            p.folders,
            vec![(path("Kunden"), Some([0, 128, 0])), (path("Kunden\\Nord"), Some([0, 64, 0])), (path("Kunden\\Nord\\Server"), None)]
        );
        assert_eq!(p.conns.len(), 4);
        assert_eq!(p.conns[0], Entry { path: path("Kunden"), name: "Portal".into(), kind: Kind::Web { url: "https://portal.example.invalid".into(), ignore_cert: true, private: true, embedded: true } });
        assert_eq!(p.conns[1], Entry { path: path("Kunden\\Nord\\Server"), name: "SRV01".into(), kind: Kind::Rdp { host: "10.0.0.10".into() } });
        assert_eq!(p.conns[2].path, Vec::<String>::new());
        assert_eq!(p.skipped, vec!["Dateien (FTP/SCP)".to_string(), "Exot (Typ 77)".to_string()]);
    }

    #[test]
    fn parse_errors() {
        assert!(parse("kein json").is_err());
        assert!(parse(r#"{"Version": 2}"#).is_err());
        assert_eq!(parse(r#"{"Connections": []}"#).unwrap(), Plan::default());
        assert_eq!(rdm_color("[Unbekannt]"), None);
        assert_eq!(split_path("Kunden\\Nord;Server"), path("Kunden\\Nord"), "in mehreren Ordnern: der erste");
        assert_eq!(rdm_color("Green"), None);
        assert_eq!(rdm_color(" [green] "), Some([0, 128, 0]));
    }

    /// Probelauf mit einem echten Export, nur auf Zuruf: `REMOTEJECT_RDM_FILE=<pfad> cargo test --bin
    /// Remoteject real_export -- --ignored --nocapture`. Die Datei bleibt außerhalb des Repos.
    #[test]
    #[ignore]
    fn real_export() {
        let path = std::env::var("REMOTEJECT_RDM_FILE").expect("REMOTEJECT_RDM_FILE");
        let plan = parse(&String::from_utf8_lossy(&std::fs::read(path).unwrap())).unwrap();
        let (_g, mut app) = crate::testutil::demo_app("rdmreal", None);
        let mut log = Vec::new();
        let d = import(&mut app, ROOT_FOLDER, &plan, &mut log).unwrap();
        assert!(app.new_dialogs.is_empty(), "{log:?}");
        println!("{d:?}\nübersprungen: {:?}", plan.skipped);
        for l in &log {
            println!("{l}");
        }
        assert_eq!(import(&mut app, ROOT_FOLDER, &plan, &mut Vec::new()).unwrap().conns_new, 0);
    }

    /// Offene Assistenten (alles außer Meldungen) und die Texte der Meldungen
    fn opened(app: &mut App) -> (usize, Vec<String>) {
        let mut wizards = 0;
        let mut msgs = Vec::new();
        for d in app.new_dialogs.iter_mut() {
            match d.as_any().and_then(|a| a.downcast_mut::<crate::app::MsgBox>()) {
                Some(m) => msgs.push(m.text.clone()),
                None => wizards += 1,
            }
        }
        (wizards, msgs)
    }

    /// In die gemeinsame Datenbank importieren nur Administratoren, in den eigenen persönlichen
    /// Bereich jede Rolle: ohne Bereich kommt statt des Assistenten der Hinweis aufs Anlegen, mit
    /// Bereich öffnet jeder Import-Assistent.
    #[test]
    fn only_admins_open_import_wizards() {
        let opens: [fn(&mut App, Option<String>); 3] = [open, super::super::rdp_import::open, super::super::ad_import::open];
        {
            // Die Demo hält eine Sperre: erst freigeben, dann die nächste öffnen
            let (_g, mut app) = crate::testutil::demo_app("rdmimport-rolle", Some("bearbeiter"));
            assert!(app.can_edit() && !app.is_admin() && app.personal.is_none());
            for o in opens {
                o(&mut app, None);
                let (wizards, msgs) = opened(&mut app);
                assert_eq!(wizards, 0, "ohne Bereich kein Assistent");
                assert!(msgs.len() == 1 && msgs[0].contains(crate::dialogs::personal::label_create()), "{msgs:?}");
                app.new_dialogs.clear();
            }
            // Mit eigenem Bereich öffnen alle drei
            app.db.file().unwrap().create_personal_area().expect("Bereich anlegen");
            app.reload_all();
            assert!(app.personal.is_some());
            for o in opens {
                o(&mut app, None);
            }
            assert_eq!(opened(&mut app), (3, Vec::new()));
            // Ziel bleibt für den Bearbeiter nur der Bereich, nicht die Wurzel des Teams
            let area = app.personal.clone().unwrap();
            assert!(!super::super::may_import_into(&app, ROOT_FOLDER) && super::super::may_import_into(&app, &area));
            assert!(super::super::check_target(&app, ROOT_FOLDER).is_err());
        }
        let (_g, mut app) = crate::testutil::demo_app("rdmimport-admin", None);
        for o in opens {
            o(&mut app, None);
        }
        assert_eq!(opened(&mut app), (3, Vec::new()));
    }

    /// Ein Leser mit eigenem Bereich importiert dorthin: der Assistent öffnet, als Ziel stehen nur
    /// der Bereich und Ordner darin zur Wahl (ein vorgewählter Team-Ordner fällt weg), Ordner,
    /// Verbindungen und Web-Einstellungen entstehen im Bereich, und ein anderes Konto sieht nichts
    /// davon.
    #[test]
    fn reader_imports_into_own_area() {
        use crate::model::same_id;
        use crate::store::Store;
        let (_g, mut app) = crate::testutil::demo_app("rdmimport-leser", Some("leser"));
        assert!(!app.can_edit() && !app.is_admin());
        let area = app.personal.clone().expect("Bereich aus seed_demo");
        open(&mut app, Some(ROOT_FOLDER.to_string()));
        assert_eq!(opened(&mut app).0, 1, "Assistent offen");
        let w = app.new_dialogs.iter_mut().find_map(|d| d.as_any().and_then(|a| a.downcast_mut::<RdmImport>())).expect("RDM-Import");
        assert_eq!(w.folder, None, "die Wurzel ist für den Leser kein Ziel");
        app.new_dialogs.clear();
        let opts = super::super::folder_options(&app);
        assert!(opts.iter().any(|(id, _)| same_id(id, &area)), "{opts:?}");
        assert!(opts.iter().all(|(id, _)| app.in_personal(id)), "keine Team-Ordner: {opts:?}");
        assert!(super::super::check_target(&app, ROOT_FOLDER).is_err() && super::super::check_target(&app, &area).is_ok());

        let plan = parse(SAMPLE).unwrap();
        // Lehnt der Speicher ab: Fehler zurück, keine Zeile "angelegt", nichts bleibt
        let (n, mut log) = ((app.folders.len(), app.conns.len()), Vec::new());
        assert!(import(&mut app, ROOT_FOLDER, &plan, &mut log).is_err());
        assert!(log.is_empty() && app.new_dialogs.is_empty(), "{log:?}");
        assert_eq!((app.folders.len(), app.conns.len()), n);
        let mut log = Vec::new();
        let d = import(&mut app, &area, &plan, &mut log).unwrap();
        assert!(app.new_dialogs.is_empty(), "gespeichert: {log:?}");
        assert_eq!(d, Done { folders_new: 3, conns_new: 4, conns_existing: 0 });
        app.reload_all();
        let folder = |name: &str| app.folders.iter().find(|f| f.name == name && !f.deleted).cloned().expect(name);
        let kunden = folder("Kunden");
        assert!(same_id(&kunden.parent, &area));
        for f in ["Kunden", "Nord", "Server"] {
            assert!(app.in_personal(&folder(f).id), "{f} im Bereich");
        }
        let conn = |name: &str| app.conns.iter().find(|c| c.name == name && !c.deleted).cloned().expect(name);
        for c in ["Portal", "SRV01", "Ohne Ordner", "Router"] {
            assert!(app.in_personal(&conn(c).parent), "{c} im Bereich");
        }
        let prof = app.profile(conn("Portal").setting.as_deref().expect("eigene Einstellungen")).cloned().expect("Einstellungen");
        assert!(same_id(&prof.scope, &kunden.id) && app.in_personal(&prof.scope), "{}", prof.scope);

        let other = app.demo_store_as("bearbeiter").expect("bearbeiter");
        assert!(!other.load_folders().iter().any(|f| ["Kunden", "Nord", "Server"].contains(&f.name.as_str())));
        assert!(!other.load_connections().iter().any(|c| ["Portal", "SRV01", "Ohne Ordner", "Router"].contains(&c.name.as_str())));
        assert!(!other.load_settings().iter().any(|p| same_id(&p.id, &prof.id)));
    }

    /// Import in die Demo: Ordner mit Farbe, Verbindungen an ihrem Platz, Web-Einstellungen nur wo
    /// nötig; ein zweiter Import legt nichts doppelt an.
    #[test]
    fn import_twice_creates_nothing_twice() {
        let (_g, mut app) = crate::testutil::demo_app("rdmimport", None);
        let plan = parse(SAMPLE).unwrap();
        let mut log = Vec::new();
        let d = import(&mut app, ROOT_FOLDER, &plan, &mut log).unwrap();
        assert!(app.new_dialogs.is_empty(), "gespeichert: {log:?}");
        assert_eq!(d, Done { folders_new: 3, conns_new: 4, conns_existing: 0 });
        app.reload_all();
        let folder = |name: &str| app.folders.iter().find(|f| f.name == name && !f.deleted).cloned().expect(name);
        let (kunden, nord, server) = (folder("Kunden"), folder("Nord"), folder("Server"));
        assert!(crate::model::same_id(&kunden.parent, ROOT_FOLDER));
        assert!(crate::model::same_id(&nord.parent, &kunden.id) && crate::model::same_id(&server.parent, &nord.id));
        assert_eq!(kunden.icon, crate::icons::folder_color_id([0, 128, 0]));
        assert_eq!(server.icon, crate::icons::ICON_FOLDER);
        let conn = |name: &str| app.conns.iter().find(|c| c.name == name).cloned().expect(name);
        let srv = conn("SRV01");
        assert_eq!((srv.protocol, srv.target.as_str()), (Protocol::Rdp, "10.0.0.10"));
        assert!(crate::model::same_id(&srv.parent, &server.id));
        assert_eq!(conn("Ohne Ordner").target, "srv02.example.invalid:3390");
        let portal = conn("Portal");
        assert!(crate::model::same_id(&portal.parent, &kunden.id));
        match app.profile(portal.setting.as_deref().expect("eigene Einstellungen")).map(|p| p.data.clone()) {
            Some(ProtoSettings::Web(w)) => assert!(w.ignore_cert_errors && w.private_mode && w.display == 0, "{w:?}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(conn("Router").setting, None, "nichts abweichend: erbt");

        let mut log = Vec::new();
        let d = import(&mut app, ROOT_FOLDER, &plan, &mut log).unwrap();
        assert_eq!(d, Done { folders_new: 0, conns_new: 0, conns_existing: 4 });
        app.reload_all();
        assert_eq!(app.folders.iter().filter(|f| f.name == "Kunden" && !f.deleted).count(), 1);
        assert_eq!(app.conns.iter().filter(|c| c.name == "SRV01" && !c.deleted).count(), 1);
    }
}
