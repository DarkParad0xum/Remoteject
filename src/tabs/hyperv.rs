//! Hyper-V Dashboard: VMs eines Hosts über CIM (root\virtualization\v2) per PowerShell,
//! Zustand ändern, Konsole (vmconnect) öffnen, Host-Ressourcen anzeigen.
//! Alle Abfragen laufen in Threads; Kennwörter gehen per Umgebungsvariable an PowerShell.

use super::logbook::{columns, head_cell, table, text_cell};
use crate::app::{App, Tab, TabView};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::model::{Connection, Protocol, RdpConfig};
use crate::plugins::ps_quote;
use crate::ui_util;
use crate::wts::fmt_duration;
use egui::{vec2, Align, Layout, Sense, Stroke};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct Vm {
    name: String,
    id: String,
    state: i64,
    health: i64,
    uptime_ms: u64,
}

enum Msg {
    Vms(Result<Vec<Vm>, String>),
    Res(Result<String, String>),
    Done(String, Result<(), String>),
}

/// Alles, was ein Hintergrund-Aufruf braucht (Send).
#[derive(Clone)]
struct Target {
    host: String,
    user: String,
    password: String,
}

#[derive(Clone, Copy)]
enum Action {
    State(u16),
    Shutdown,
}

fn state_text(s: i64) -> String {
    match s {
        2 => t("Gestartet", "Running").into(),
        3 => t("Beendet", "Off").into(),
        9 => t("Pausiert", "Paused").into(),
        6 => t("Gespeichert", "Saved").into(),
        n => n.to_string(),
    }
}

fn health_text(h: i64) -> String {
    match h {
        5 => "Ok".into(),
        20 => t("Fehler", "Error").into(),
        25 => t("Kritischer Fehler", "Critical error").into(),
        n => n.to_string(),
    }
}

fn is_local(host: &str) -> bool {
    let h = host.trim();
    h.is_empty() || h == "." || h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || std::env::var("COMPUTERNAME").map(|c| c.eq_ignore_ascii_case(h)).unwrap_or(false)
}

/// Baut das Skript: CIM-Sitzung (WSMan, sonst DCOM) zum Host, dann `body`.
/// Ergebnis wird als JSON auf stdout geschrieben, Fehler als {"error": "..."}.
fn script(tg: &Target, body: &str) -> String {
    let mut s = String::from("$ProgressPreference='SilentlyContinue';$ErrorActionPreference='Stop';[Console]::OutputEncoding=[Text.Encoding]::UTF8;try{$p=@{};");
    if !is_local(&tg.host) {
        s += &format!("$p.ComputerName={};", ps_quote(tg.host.trim()));
        if !tg.user.is_empty() && !tg.password.is_empty() {
            s += "$p.Credential=New-Object System.Management.Automation.PSCredential($env:REMOTEJECT_HV_USER,(ConvertTo-SecureString $env:REMOTEJECT_HV_PW -AsPlainText -Force));";
        }
    }
    s += "try{$s=New-CimSession @p}catch{$s=New-CimSession @p -SessionOption (New-CimSessionOption -Protocol Dcom)};";
    s += body;
    s += "}catch{[Console]::Out.Write((ConvertTo-Json -Compress -InputObject @{error=$_.Exception.Message}));exit 1}";
    s
}

/// So lange wartet eine Abfrage auf den Host
const QUERY_LIMIT: Duration = Duration::from_secs(90);
/// So lange wartet eine Aktion auf ihren Auftrag (Job) am Host, Speichern und Anhalten dauern
const JOB_SECS: u64 = 120;

/// PowerShell unsichtbar starten, Skript als -EncodedCommand, JSON-Antwort zurück.
fn run_ps(tg: &Target, body: &str, limit: Duration) -> Result<serde_json::Value, String> {
    let sc = script(tg, body);
    let bytes: Vec<u8> = sc.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let enc = crate::app::base64_encode(&bytes);
    let mut cmd = std::process::Command::new(crate::winutil::system_file("WindowsPowerShell\\v1.0\\powershell.exe"));
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-OutputFormat", "Text", "-EncodedCommand", &enc])
        .env("REMOTEJECT_HV_USER", &tg.user)
        .env("REMOTEJECT_HV_PW", &tg.password);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = crate::plugins::output_within(&mut cmd, limit).map_err(|e| format!("PowerShell: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().trim_start_matches('\u{feff}').to_string();
    if text.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr).lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("#<") && !l.starts_with('<')).take(3).collect::<Vec<_>>().join(" ");
        return Err(if err.is_empty() { t("Keine Antwort von PowerShell", "No response from PowerShell").into() } else { err });
    }
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| text.chars().take(300).collect::<String>())?;
    if let Some(e) = v.get("error").and_then(|e| e.as_str()) {
        return Err(e.trim().to_string());
    }
    Ok(v)
}

fn query_vms(tg: &Target) -> Result<Vec<Vm>, String> {
    let body = "$v=@(Get-CimInstance -CimSession $s -Namespace root\\virtualization\\v2 -ClassName Msvm_ComputerSystem | Where-Object { $_.Name -match '^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-' } | Select-Object ElementName,Name,EnabledState,HealthState,OnTimeInMilliseconds);[Console]::Out.Write((ConvertTo-Json -Compress -InputObject $v))";
    let v = run_ps(tg, body, QUERY_LIMIT)?;
    let arr = match v {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Null => Vec::new(),
        o => vec![o],
    };
    let num = |x: &serde_json::Value| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)).or_else(|| x.as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
    let mut vms: Vec<Vm> = arr
        .iter()
        .map(|o| Vm {
            name: o.get("ElementName").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            id: o.get("Name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            state: o.get("EnabledState").map(num).unwrap_or(0),
            health: o.get("HealthState").map(num).unwrap_or(0),
            uptime_ms: o.get("OnTimeInMilliseconds").map(num).unwrap_or(0).max(0) as u64,
        })
        .collect();
    vms.sort_by(|a, b| crate::app::natural_cmp(&a.name, &b.name));
    Ok(vms)
}

fn query_resources(tg: &Target) -> Result<String, String> {
    let body = "$os=Get-CimInstance -CimSession $s -ClassName Win32_OperatingSystem;$cpu=(Get-CimInstance -CimSession $s -ClassName Win32_Processor | Measure-Object -Property LoadPercentage -Average).Average;[Console]::Out.Write((ConvertTo-Json -Compress -InputObject @{cpu=$cpu;total=$os.TotalVisibleMemorySize;free=$os.FreePhysicalMemory}))";
    let v = run_ps(tg, body, QUERY_LIMIT)?;
    let f = |k: &str| v.get(k).and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0.0);
    let (cpu, total, free) = (f("cpu"), f("total"), f("free"));
    let gb = |kb: f64| {
        crate::i18n::decimal(&format!("{:.1}", kb / 1024.0 / 1024.0))
    };
    Ok(tf("CPU {} % | RAM {}GB von {}GB", "CPU {} % | RAM {}GB of {}GB", &[&format!("{cpu:.0}"), &gb(total - free), &gb(total)]))
}

/// Prüft das Ergebnis `$r` von `method`: 0 ist fertig, 4096 heißt nur, dass der Host einen Auftrag
/// begonnen hat. Dann bis zu dessen Ende warten (JobState 7 und 32768 sind gut) und seinen Fehler melden.
fn check_result(method: &str) -> String {
    let late = ps_quote(&tf("Der Auftrag läuft nach {} Sekunden noch, der Ausgang ist offen.", "The job is still running after {} seconds, the outcome is open.", &[&JOB_SECS.to_string()]));
    format!(
        "if($r.ReturnValue -eq 4096){{if($r.Job){{$end=(Get-Date).AddSeconds({JOB_SECS});\
        while($true){{$j=Get-CimInstance -CimSession $s -InputObject $r.Job;if($j.JobState -ge 7){{break}};if((Get-Date) -gt $end){{throw {late}}};Start-Sleep -Milliseconds 500}};\
        if($j.JobState -ne 7 -and $j.JobState -ne 32768){{if($j.ErrorDescription){{throw $j.ErrorDescription}};throw ('{method}: JobState '+$j.JobState+', '+$j.ErrorCode)}}}}}}\
        elseif($r.ReturnValue -ne 0){{throw ('{method}: '+$r.ReturnValue)}};"
    )
}

fn vm_action(tg: &Target, vm_id: &str, a: Action) -> Result<(), String> {
    if !vm_id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') || vm_id.is_empty() {
        return Err("VM-Id".into());
    }
    run_ps(tg, &action_body(vm_id, a), Duration::from_secs(JOB_SECS + 60)).map(|_| ())
}

fn action_body(vm_id: &str, a: Action) -> String {
    let head = format!(
        "$vm=Get-CimInstance -CimSession $s -Namespace root\\virtualization\\v2 -ClassName Msvm_ComputerSystem -Filter \"Name='{vm_id}'\";if(-not $vm){{throw {}}};",
        ps_quote(t("VM nicht gefunden", "VM not found"))
    );
    let act = match a {
        Action::State(n) => format!(
            "$r=Invoke-CimMethod -CimSession $s -InputObject $vm -MethodName RequestStateChange -Arguments @{{RequestedState=[uint16]{n}}};{}",
            check_result("RequestStateChange")
        ),
        // Ohne die Komponente im Gast geht nur das harte Ausschalten, und das entscheidet der Benutzer
        Action::Shutdown => format!(
            "$sd=Get-CimAssociatedInstance -CimSession $s -InputObject $vm -ResultClassName Msvm_ShutdownComponent;if(-not $sd){{throw {}}};$r=Invoke-CimMethod -CimSession $s -InputObject $sd -MethodName InitiateShutdown -Arguments @{{Force=$true;Reason='Remoteject'}};{}",
            ps_quote(t(
                "Die VM lässt sich nicht herunterfahren, ihre Integrationsdienste antworten nicht. Sie läuft unverändert weiter; hart beenden geht mit \"Ausschalten\".",
                "The VM cannot be shut down, its integration services do not respond. It keeps running unchanged; use \"Turn off\" to stop it hard.",
            )),
            check_result("InitiateShutdown")
        ),
    };
    format!("{head}{act}[Console]::Out.Write('{{\"ok\":true}}')")
}

pub struct HyperVTab {
    pub conn: Connection,
    vms: Vec<Vm>,
    selected: Option<String>,
    loading: bool,
    error: Option<String>,
    resources: Option<String>,
    res_loading: bool,
    cfg: RdpConfig,
    target: Option<Target>,
    last_refresh: Option<Instant>,
    last_res: Option<Instant>,
    refresh_at: Option<Instant>,
    refreshed_text: String,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl HyperVTab {
    pub fn new(c: &Connection) -> Self {
        let (tx, rx) = channel();
        Self {
            conn: c.clone(),
            vms: Vec::new(),
            selected: None,
            loading: false,
            error: None,
            resources: None,
            res_loading: false,
            cfg: RdpConfig::default(),
            target: None,
            last_refresh: None,
            last_res: None,
            refresh_at: None,
            refreshed_text: String::new(),
            tx,
            rx,
        }
    }

    fn make_target(&self, app: &App) -> Target {
        let c = app.conn(&self.conn.id).cloned().unwrap_or_else(|| self.conn.clone());
        let (user, password) = match app.effective_credential(&c) {
            Some(cr) if !cr.username.trim().is_empty() && !cr.password.is_empty() => {
                let u = cr.username.trim().to_string();
                let full = if !cr.domain.trim().is_empty() && !u.contains('\\') && !u.contains('@') { format!("{}\\{}", cr.domain.trim(), u) } else { u };
                (full, cr.password)
            }
            _ => (String::new(), String::new()),
        };
        Target { host: c.target.clone(), user, password }
    }

    fn spawn(&self, ctx: &egui::Context, f: impl FnOnce(&Target) -> Msg + Send + 'static) {
        let Some(tg) = self.target.clone() else { return };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f(&tg));
            ctx.request_repaint();
        });
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.last_refresh = Some(Instant::now());
        self.spawn(ctx, |tg| Msg::Vms(query_vms(tg)));
    }

    fn refresh_resources(&mut self, ctx: &egui::Context) {
        if self.res_loading {
            return;
        }
        self.res_loading = true;
        self.last_res = Some(Instant::now());
        self.spawn(ctx, |tg| Msg::Res(query_resources(tg)));
    }

    fn poll(&mut self, app: &mut App, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Vms(r) => {
                    self.loading = false;
                    self.refreshed_text = chrono::Local::now().format("%H:%M:%S").to_string();
                    match r {
                        Ok(v) => {
                            self.vms = v;
                            self.error = None;
                        }
                        Err(e) => {
                            // Die Liste lädt sich selbst neu: derselbe Fehler kommt nur einmal ins Logbuch
                            if self.error.as_ref() != Some(&e) {
                                app.log("Error", &format!("Hyper-V [{}]: {e}", self.conn.name), "Remoteject.HyperV.Refresh");
                            }
                            self.error = Some(e);
                        }
                    }
                }
                Msg::Res(r) => {
                    self.res_loading = false;
                    self.resources = Some(r.unwrap_or_else(|e| format!("{}: {e}", t("Ressourcen nicht verfügbar", "Resources not available"))));
                }
                Msg::Done(what, r) => {
                    match r {
                        Ok(()) => app.log("Info", &format!("Hyper-V [{}] {what}", self.conn.name), "Remoteject.HyperV.RequestStateChange"),
                        Err(e) => {
                            app.log("Error", &format!("Hyper-V [{}] {what}: {e}", self.conn.name), "Remoteject.HyperV.RequestStateChange");
                            app.error("Hyper-V", &format!("{what}\n{e}"));
                        }
                    }
                    self.refresh(ctx);
                    self.refresh_at = Some(Instant::now() + Duration::from_secs(3));
                }
            }
        }
    }

    fn selected_vm(&self) -> Option<&Vm> {
        let id = self.selected.as_deref()?;
        self.vms.iter().find(|v| v.id == id)
    }

    fn connect_vm(&self, app: &mut App, vm: &Vm) {
        let c = app.conn(&self.conn.id).cloned().unwrap_or_else(|| self.conn.clone());
        let title = format!("{} [{}]", c.name, vm.name);
        let mut spec = app.build_spec(&c, None);
        spec.hyperv_vm = Some(vm.name.clone());
        spec.name = title.clone();
        match app.sessions.start(spec, false) {
            Ok(id) => {
                app.tabs.push(Tab::Session { id });
                app.active_tab = app.tabs.len() - 1;
                if let Some(s) = app.sessions.get_mut(id) {
                    s.title = title.clone();
                }
                app.log("Info", &format!("{} -> {}", t("Verbindung wird aufgebaut", "Connecting"), title), "Remoteject.Connect");
            }
            Err(e) => {
                app.log("Error", &format!("{} -> {}: {}", t("Verbindung fehlgeschlagen", "Connection failed"), title, e), "Remoteject.Connect");
                app.error(t("Verbindungsfehler", "Connection error"), &e);
            }
        }
    }

    /// Aktion im Hintergrund, bei Bedarf nach Rückfrage.
    fn action(&mut self, app: &mut App, ctx: &egui::Context, vm: &Vm, a: Action, label: &'static str, ask: Option<String>) {
        let Some(tg) = self.target.clone() else { return };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let (id, name) = (vm.id.clone(), vm.name.clone());
        let run = move || {
            std::thread::spawn(move || {
                let r = vm_action(&tg, &id, a);
                let _ = tx.send(Msg::Done(format!("{label} -> {name}"), r));
                ctx.request_repaint();
            });
        };
        match ask {
            Some(q) => app.ask("Hyper-V", &q, Box::new(move |_app: &mut App| run())),
            None => run(),
        }
    }
}

impl TabView for HyperVTab {
    fn title(&self) -> String {
        format!("Hyper-V Dashboard [{}]", self.conn.name)
    }
    fn glyph(&self) -> Glyph {
        Glyph::Server
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        let ctx = ui.ctx().clone();
        let pal = app.pal;
        let dark = app.dark();
        if self.target.is_none() {
            self.cfg = app.db.get_config(Protocol::Rdp);
            self.target = Some(self.make_target(app));
            self.refresh(&ctx);
            if self.cfg.hyperv_host_resources {
                self.refresh_resources(&ctx);
            }
        }
        self.poll(app, &ctx);
        // Zeitgesteuert aktualisieren
        let now = Instant::now();
        if self.refresh_at.map(|at| now >= at).unwrap_or(false) {
            self.refresh_at = None;
            self.refresh(&ctx);
        }
        if self.cfg.hyperv_auto_refresh {
            let secs = self.cfg.hyperv_refresh_secs.max(5) as u64;
            if self.last_refresh.map(|l| l.elapsed().as_secs() >= secs).unwrap_or(true) {
                self.refresh(&ctx);
            }
        }
        if self.cfg.hyperv_host_resources {
            let secs = self.cfg.hyperv_resources_secs.max(2) as u64;
            if self.last_res.map(|l| l.elapsed().as_secs() >= secs).unwrap_or(true) {
                self.refresh_resources(&ctx);
            }
        }
        if self.cfg.hyperv_auto_refresh || self.cfg.hyperv_host_resources || self.refresh_at.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        // Kopf: Host und Ressourcen
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("Hyper-V Host: {}", self.conn.target)).size(14.0).color(pal.label_blue));
            if self.loading {
                ui.spinner();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.cfg.hyperv_host_resources {
                    match &self.resources {
                        Some(r) => {
                            ui.label(r.as_str());
                        }
                        None => {
                            ui.label(egui::RichText::new(t("Ressourcen werden geladen ...", "Loading resources ...")).color(pal.text_weak));
                        }
                    }
                }
            });
        });
        ui.add_space(4.0);

        // Schaltflächen
        let sel = self.selected_vm().cloned();
        let st = sel.as_ref().map(|v| v.state).unwrap_or(0);
        let has = sel.is_some();
        // Warum ein Knopf ruht: nichts ausgewählt, oder der Zustand passt nicht
        let no = |fits: bool, state: &'static str| if !has { Some(t("Erst eine virtuelle Maschine auswählen.", "Select a virtual machine first.")) } else { (!fits).then_some(state) };
        let runs = t("Geht nur, wenn die virtuelle Maschine läuft.", "Only while the virtual machine is running.");
        let mut do_connect = false;
        let mut todo: Option<(Action, &'static str, Option<String>)> = None;
        ui.horizontal(|ui| {
            if ui_util::why(ui_util::icon_button(ui, Glyph::Connect, t("Verbinden", "Connect"), has), no(true, "")).clicked() {
                do_connect = true;
            }
            ui.add_space(8.0);
            if ui_util::why(ui_util::icon_button(ui, Glyph::Check, t("Starten", "Start"), has && st != 2), no(st != 2, t("Die virtuelle Maschine läuft schon.", "The virtual machine is already running."))).clicked() {
                todo = Some((Action::State(2), t("Starten", "Start"), None));
            }
            if ui_util::why(ui_util::icon_button_w(ui, Glyph::Exit, t("Herunterfahren", "Shut down"), has && st == 2, 110.0), no(st == 2, runs)).clicked() {
                let name = sel.as_ref().map(|v| v.name.clone()).unwrap_or_default();
                todo = Some((Action::Shutdown, t("Herunterfahren", "Shut down"), Some(tf("Soll \"{}\" heruntergefahren werden?", "Shut down \"{}\"?", &[&name]))));
            }
            if ui_util::why(ui_util::icon_button_w(ui, Glyph::Disconnect, t("Ausschalten", "Turn off"), has && (st == 2 || st == 9), 100.0), no(st == 2 || st == 9, runs)).clicked() {
                let name = sel.as_ref().map(|v| v.name.clone()).unwrap_or_default();
                todo = Some((Action::State(3), t("Ausschalten", "Turn off"), Some(tf("Soll \"{}\" ausgeschaltet werden? Nicht gespeicherte Daten gehen verloren.", "Turn off \"{}\"? Unsaved data will be lost.", &[&name]))));
            }
            if ui_util::why(ui_util::icon_button(ui, Glyph::Clear, t("Pause", "Pause"), has && st == 2), no(st == 2, runs)).clicked() {
                todo = Some((Action::State(9), t("Pause", "Pause"), None));
            }
            if ui_util::why(ui_util::icon_button(ui, Glyph::Refresh, "Reset", has && st == 2), no(st == 2, runs)).clicked() {
                let name = sel.as_ref().map(|v| v.name.clone()).unwrap_or_default();
                todo = Some((Action::State(11), "Reset", Some(tf("Soll \"{}\" zurückgesetzt werden?", "Reset \"{}\"?", &[&name]))));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui_util::icon_button_w(ui, Glyph::Refresh, t("Aktualisieren", "Refresh"), !self.loading, 100.0).clicked() {
                    self.cfg = app.db.get_config(Protocol::Rdp);
                    self.target = Some(self.make_target(app));
                    self.refresh(&ctx);
                    if self.cfg.hyperv_host_resources {
                        self.refresh_resources(&ctx);
                    }
                }
                if !self.refreshed_text.is_empty() {
                    ui.label(egui::RichText::new(tf("Stand {}", "As of {}", &[&self.refreshed_text])).color(pal.text_weak));
                }
            });
        });
        if let Some(e) = &self.error {
            ui.colored_label(pal.danger, e);
        }
        ui.add_space(2.0);

        // VM-Liste
        let h = ui.available_height() - 26.0;
        let cols = columns(ui.available_width(), &[1.5, 0.8, 0.8, 0.8, 1.6]);
        let heads = [t("Name", "Name"), t("Status", "Status"), t("Integrität", "Health"), t("Laufzeit", "Uptime"), "Id"];
        let mut clicked: Option<(String, bool)> = None;
        let selected = self.selected.clone();
        egui::Frame::new().fill(pal.grid_bg).stroke(Stroke::new(1.0, pal.grid_line)).show(ui, |ui| {
            table(ui, "hyperv_table", cols, h)
                .header(24.0, |mut head| {
                    for name in heads {
                        head.col(|ui| {
                            head_cell(ui, &pal, name, None);
                        });
                    }
                })
                .body(|body| {
                    body.rows(22.0, self.vms.len(), |mut row| {
                        let v = &self.vms[row.index()];
                        row.set_selected(selected.as_deref() == Some(v.id.as_str()));
                        row.col(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                            crate::icons::paint(ui.painter(), r, Glyph::Monitor, dark);
                            text_cell(ui, &v.name);
                        });
                        row.col(|ui| {
                            let (mark, col) = match v.state {
                                2 => (ui_util::Mark::On, pal.ok),
                                9 | 6 => (ui_util::Mark::Half, pal.warn),
                                _ => (ui_util::Mark::Off, pal.text_weak),
                            };
                            let (d, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                            ui_util::paint_mark(ui.painter(), d.center(), 4.0, mark, col);
                            text_cell(ui, &state_text(v.state));
                        });
                        row.col(|ui| text_cell(ui, &health_text(v.health)));
                        row.col(|ui| text_cell(ui, &if v.uptime_ms > 0 { fmt_duration((v.uptime_ms / 1000) as i64, true) } else { String::new() }));
                        row.col(|ui| text_cell(ui, &v.id));
                        let r = row.response();
                        if r.clicked() || r.double_clicked() || r.secondary_clicked() {
                            clicked = Some((v.id.clone(), r.double_clicked()));
                        }
                    });
                });
        });
        if let Some((id, dbl)) = clicked {
            self.selected = Some(id);
            if dbl {
                do_connect = true;
            }
        }
        if do_connect {
            if let Some(vm) = self.selected_vm().cloned() {
                self.connect_vm(app, &vm);
            }
        }
        if let (Some((a, label, ask)), Some(vm)) = (todo, sel) {
            self.action(app, &ctx, &vm, a, label, ask);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Herunterfahren schaltet nie hart aus, und 4096 (Auftrag begonnen) gilt nicht als fertig.
    #[test]
    fn shutdown_never_turns_off_and_jobs_are_awaited() {
        for (a, method) in [(Action::Shutdown, "InitiateShutdown"), (Action::State(3), "RequestStateChange")] {
            let b = action_body("0-A", a);
            assert!(!b.contains("Stop-VM") && !b.contains("TurnOff"), "{b}");
            assert!(b.contains(method) && b.contains("$r.Job") && b.contains("JobState"), "{b}");
        }
    }

    /// Die Prüfung läuft in der echten PowerShell, nur `Get-CimInstance` ist ersetzt.
    #[test]
    fn job_result_decides() {
        let run = |ret: u32, job: &str| {
            let fake = format!("function Get-CimInstance {{ param($CimSession,$InputObject) {job} }};$s=$null;$r=[pscustomobject]@{{ReturnValue={ret};Job=1}};");
            let body = format!("{fake}{}[Console]::Out.Write('{{\"ok\":true}}')", check_result("Test"));
            let sc = format!("$ErrorActionPreference='Stop';try{{{body}}}catch{{[Console]::Out.Write('Fehler: '+$_.Exception.Message)}}");
            crate::plugins::powershell(&sc).unwrap()
        };
        assert_eq!(run(0, "throw 'nicht gefragt'").trim(), "{\"ok\":true}");
        assert_eq!(run(4096, "[pscustomobject]@{JobState=7}").trim(), "{\"ok\":true}");
        assert_eq!(run(4096, "$script:n++;[pscustomobject]@{JobState=$(if($script:n -lt 3){4}else{10});ErrorDescription='zu wenig Speicher'}").trim(), "Fehler: zu wenig Speicher");
        assert_eq!(run(32775, "").trim(), "Fehler: Test: 32775");
    }
}
