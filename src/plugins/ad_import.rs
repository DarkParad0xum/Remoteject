//! Plugin "Active Directory Import": Assistent Anmeldung > OU auswählen > Computer wählen >
//! Import starten > Import. Abfragen laufen über PowerShell ([adsi] / DirectorySearcher). Gespeichert wird
//! am Ende in einem Vorgang; ein erneuter Import legt die Verbindungen noch einmal an.

use super::{json_rows, jstr, powershell, powershell_env, ps_quote, saved, spawn, wizard, wizard_buttons};
use crate::app::{App, DialogView};
use crate::i18n::{t, tf, tk};
use crate::icons::Glyph;
use crate::model::{Connection, Protocol};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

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
    let fqdn = std::env::var("USERDNSDOMAIN").unwrap_or_default().to_lowercase();
    app.open_dialog(Box::new(AdImport {
        id: format!("ad_import_{}", NEXT.fetch_add(1, Ordering::Relaxed)),
        page: 0,
        fqdn,
        user: String::new(),
        pw: String::new(),
        current: true,
        nodes: Vec::new(),
        sel_node: None,
        root_rx: None,
        ou_rx: Vec::new(),
        ou_error: String::new(),
        computers: Vec::new(),
        comp_rx: None,
        comp_for: None,
        comp_error: String::new(),
        all: false,
        folder,
        proto: Some(Protocol::Rdp),
        use_ip: false,
        use_fqdn: false,
        log: Vec::new(),
        total: 0,
        found: Vec::new(),
        imp_rx: None,
        cancel: Arc::new(AtomicBool::new(false)),
        finished: false,
        target_folder: String::new(),
        target_proto: Protocol::Rdp,
    }));
}

/// Zugangsdaten für die LDAP-Abfragen.
#[derive(Clone)]
struct Ldap {
    server: String,
    cred: Option<(String, String)>,
}

impl Ldap {
    /// PowerShell-Vorspann: Funktionen zum Binden und Lesen von Eigenschaften.
    fn prelude(&self) -> String {
        let make = match &self.cred {
            Some(_) => "New-Object DirectoryServices.DirectoryEntry($p, $env:REMOTEJECT_AD_USER, $env:REMOTEJECT_AD_PW)",
            None => "New-Object DirectoryServices.DirectoryEntry($p)",
        };
        format!(
            "function Get-Entry([string]$p) {{ {make} }}\n\
             function P($x, [string]$n) {{ $v = $x.Properties[$n]; if ($v -and $v.Count -gt 0) {{ [string]$v[0] }} else {{ '' }} }}\n"
        )
    }

    /// Skript ausführen, die Anmeldung kommt über die Umgebung (`prelude`).
    fn run(&self, script: &str) -> Result<String, String> {
        match &self.cred {
            Some((u, p)) => powershell_env(script, &[("REMOTEJECT_AD_USER", u), ("REMOTEJECT_AD_PW", p)]),
            None => powershell(script),
        }
    }

    fn path(&self, dn: &str) -> String {
        // `/` trennt im Pfad den Server ab und muss im Namen maskiert sein; alles andere maskiert das
        // Verzeichnis im DN selbst
        let dn = dn.replace('/', "\\/");
        if self.server.trim().is_empty() {
            format!("LDAP://{dn}")
        } else if dn.is_empty() {
            format!("LDAP://{}", self.server.trim())
        } else {
            format!("LDAP://{}/{}", self.server.trim(), dn)
        }
    }

    /// DN der Domäne (Wurzel des Baums).
    fn root(&self) -> Result<String, String> {
        let script = if self.server.trim().is_empty() {
            format!("{}$r = Get-Entry 'LDAP://RootDSE'\n$r.RefreshCache()\n[string]$r.Properties['defaultNamingContext'].Value", self.prelude())
        } else {
            format!("{}$e = Get-Entry {}\n$e.RefreshCache()\n[string]$e.Properties['distinguishedName'].Value", self.prelude(), ps_quote(&self.path("")))
        };
        let dn = self.run(&script)?;
        if dn.trim().is_empty() {
            return Err(t("Die Domäne konnte nicht gelesen werden.", "The domain could not be read.").to_string());
        }
        Ok(dn.trim().to_string())
    }

    /// Organisationseinheiten und Container direkt unter `dn`.
    fn children(&self, dn: &str) -> Result<Vec<(String, String)>, String> {
        let script = format!(
            "{}$e = Get-Entry {}\n\
             $s = New-Object DirectoryServices.DirectorySearcher($e)\n\
             $s.SearchScope = 'OneLevel'; $s.PageSize = 500\n\
             $s.Filter = '(|(objectClass=organizationalUnit)(objectClass=container)(objectClass=builtinDomain))'\n\
             foreach ($n in 'name','distinguishedName','objectClass') {{ [void]$s.PropertiesToLoad.Add($n) }}\n\
             $r = @(foreach ($x in $s.FindAll()) {{ $oc = $x.Properties['objectclass']; $cls = [string]$oc[$oc.Count - 1]\n\
               if (@('organizationalUnit','container','builtinDomain') -contains $cls) {{ [pscustomobject]@{{ n = (P $x 'name'); dn = (P $x 'distinguishedname') }} }} }})\n\
             ConvertTo-Json -InputObject $r -Compress",
            self.prelude(),
            ps_quote(&self.path(dn))
        );
        let out = self.run(&script)?;
        let mut v: Vec<(String, String)> = json_rows(&out).iter().map(|m| (jstr(m, "n"), jstr(m, "dn"))).collect();
        v.sort_by(|a, b| crate::app::natural_cmp(&a.0, &b.0));
        Ok(v)
    }

    /// Alle Computer unterhalb von `dn` (rekursiv): (Name, dNSHostName).
    fn computers(&self, dn: &str) -> Result<Vec<(String, String)>, String> {
        let script = format!(
            "{}$e = Get-Entry {}\n\
             $s = New-Object DirectoryServices.DirectorySearcher($e)\n\
             $s.SearchScope = 'Subtree'; $s.PageSize = 1000\n\
             $s.Filter = '(objectCategory=computer)'\n\
             foreach ($n in 'name','dNSHostName') {{ [void]$s.PropertiesToLoad.Add($n) }}\n\
             $r = @(foreach ($x in $s.FindAll()) {{ [pscustomobject]@{{ n = (P $x 'name'); dns = (P $x 'dnshostname') }} }})\n\
             ConvertTo-Json -InputObject $r -Compress",
            self.prelude(),
            ps_quote(&self.path(dn))
        );
        let out = self.run(&script)?;
        let mut v: Vec<(String, String)> = json_rows(&out)
            .iter()
            .map(|m| (jstr(m, "n").trim_start_matches("CN=").to_string(), jstr(m, "dns")))
            .filter(|(n, _)| !n.is_empty())
            .collect();
        v.sort_by(|a, b| crate::app::natural_cmp(&a.0, &b.0));
        Ok(v)
    }
}

/// Legt je Computer eine Verbindung an, alle in einem Vorgang: scheitert eine, bleibt keine.
fn create_all(app: &mut App, folder: &str, proto: Protocol, list: &[(String, String)]) -> Result<(), String> {
    app.grouped(|app| {
        for (name, target) in list {
            let mut c = Connection::new(folder, proto);
            c.name = name.clone();
            c.target = target.clone();
            saved(app.save_conn(c))?;
        }
        Ok(())
    })
    .map_err(String::from)
}

struct OuNode {
    name: String,
    dn: String,
    depth: usize,
    children: Option<Vec<usize>>,
    expanded: bool,
    loading: bool,
}

enum ImpMsg {
    Log(String),
    Create { name: String, target: String },
    Finished { cancelled: bool },
}

type ListRx = Receiver<Result<Vec<(String, String)>, String>>;

struct AdImport {
    id: String,
    page: u8,
    fqdn: String,
    user: String,
    pw: String,
    current: bool,
    nodes: Vec<OuNode>,
    sel_node: Option<usize>,
    root_rx: Option<Receiver<Result<String, String>>>,
    ou_rx: Vec<(usize, ListRx)>,
    ou_error: String,
    /// (Name, dNSHostName, markiert)
    computers: Vec<(String, String, bool)>,
    comp_rx: Option<ListRx>,
    comp_for: Option<String>,
    comp_error: String,
    all: bool,
    folder: Option<String>,
    proto: Option<Protocol>,
    use_ip: bool,
    use_fqdn: bool,
    log: Vec<String>,
    total: usize,
    /// Fertig ermittelte Computer (Name, Ziel), gespeichert wird erst am Ende
    found: Vec<(String, String)>,
    imp_rx: Option<Receiver<ImpMsg>>,
    cancel: Arc<AtomicBool>,
    finished: bool,
    target_folder: String,
    target_proto: Protocol,
}

impl AdImport {
    fn ldap(&self) -> Ldap {
        Ldap { server: self.fqdn.trim().to_string(), cred: if self.current { None } else { Some((self.user.clone(), self.pw.clone())) } }
    }

    fn heading(&self) -> &'static str {
        match self.page {
            0 => t("Anmeldung", "Sign-in"),
            1 => t("OU auswählen", "Select OU"),
            2 => t("Computer wählen", "Select computers"),
            3 => t("Import starten", "Start import"),
            _ => "Import",
        }
    }

    fn start_root(&mut self, ctx: &egui::Context) {
        self.nodes.clear();
        self.sel_node = None;
        self.ou_rx.clear();
        self.ou_error.clear();
        self.comp_for = None;
        let l = self.ldap();
        self.root_rx = Some(spawn(ctx, move || l.root()));
    }

    fn load_children(&mut self, ctx: &egui::Context, idx: usize) {
        let Some(n) = self.nodes.get_mut(idx) else { return };
        if n.loading || n.children.is_some() {
            return;
        }
        n.loading = true;
        let dn = n.dn.clone();
        let l = self.ldap();
        self.ou_rx.push((idx, spawn(ctx, move || l.children(&dn))));
    }

    fn poll(&mut self, app: &mut App, ctx: &egui::Context) {
        if let Some(rx) = &self.root_rx {
            if let Ok(r) = rx.try_recv() {
                self.root_rx = None;
                match r {
                    Ok(dn) => {
                        let name = if self.fqdn.trim().is_empty() { dn.clone() } else { self.fqdn.trim().to_string() };
                        self.nodes.push(OuNode { name, dn, depth: 0, children: None, expanded: true, loading: false });
                        self.sel_node = Some(0);
                        self.load_children(ctx, 0);
                    }
                    Err(e) => self.ou_error = e,
                }
            }
        }
        let mut done = Vec::new();
        for (i, (idx, rx)) in self.ou_rx.iter().enumerate() {
            if let Ok(r) = rx.try_recv() {
                done.push((i, *idx, r));
            }
        }
        for (i, idx, r) in done.into_iter().rev() {
            self.ou_rx.remove(i);
            let depth = self.nodes[idx].depth + 1;
            let mut ids = Vec::new();
            match r {
                Ok(list) => {
                    for (name, dn) in list {
                        ids.push(self.nodes.len());
                        self.nodes.push(OuNode { name, dn, depth, children: None, expanded: false, loading: false });
                    }
                }
                Err(e) => self.ou_error = e,
            }
            let n = &mut self.nodes[idx];
            n.loading = false;
            n.children = Some(ids);
        }
        if let Some(rx) = &self.comp_rx {
            if let Ok(r) = rx.try_recv() {
                self.comp_rx = None;
                match r {
                    Ok(list) => {
                        self.computers = list.into_iter().map(|(n, d)| (n, d, false)).collect();
                        self.all = false;
                    }
                    Err(e) => self.comp_error = e,
                }
            }
        }
        if let Some(rx) = &self.imp_rx {
            let mut msgs = Vec::new();
            while let Ok(m) = rx.try_recv() {
                msgs.push(m);
            }
            for m in msgs {
                match m {
                    ImpMsg::Log(s) => self.log.push(s),
                    ImpMsg::Create { name, target } => self.found.push((name, target)),
                    ImpMsg::Finished { cancelled } => {
                        self.finished = true;
                        self.imp_rx = None;
                        let found = std::mem::take(&mut self.found);
                        let msg = if cancelled {
                            t("Import abgebrochen, es wurde nichts übernommen.", "Import cancelled, nothing was imported.").to_string()
                        } else {
                            match create_all(app, &self.target_folder, self.target_proto, &found) {
                                Ok(()) => tf("Import abgeschlossen: {} Verbindungen neu", "Import finished: {} connections new", &[&found.len().to_string()]),
                                Err(e) => {
                                    super::import_failed(app, &mut self.log, "Active Directory Import", "Plugin.AdImport", &e);
                                    break;
                                }
                            }
                        };
                        app.log("Info", &format!("Active Directory Import -> {msg}"), "Plugin.AdImport");
                        self.log.push(msg);
                        break;
                    }
                }
            }
        }
    }

    fn next(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.page {
            0 => {
                if !self.current && self.user.trim().is_empty() {
                    app.error(t("Fehlende Informationen", "Missing information"), t("Bitte Benutzername und Kennwort eingeben.", "Please enter user name and password."));
                    return;
                }
                self.start_root(ctx);
                self.page = 1;
            }
            1 => {
                let Some(idx) = self.sel_node else {
                    app.error(t("Kein Eintrag gewählt", "No entry selected"), t("Bitte eine OU auswählen.", "Please select an OU."));
                    return;
                };
                let dn = self.nodes[idx].dn.clone();
                if self.comp_for.as_deref() != Some(dn.as_str()) {
                    self.computers.clear();
                    self.comp_error.clear();
                    self.comp_for = Some(dn.clone());
                    let l = self.ldap();
                    self.comp_rx = Some(spawn(ctx, move || l.computers(&dn)));
                }
                self.page = 2;
            }
            2 => {
                if !self.computers.iter().any(|c| c.2) {
                    app.error(t("Kein Eintrag gewählt", "No entry selected"), t("Sie müssen mindestens einen Eintrag markieren", "You must check at least one entry"));
                    return;
                }
                self.page = 3;
            }
            3 => {
                let (Some(folder), Some(proto)) = (self.folder.clone(), self.proto) else {
                    app.error(t("Fehlende Informationen", "Missing information"), t("Es muss ein Verbindungstyp & ein Ordner gewählt werden", "A connection type and a folder must be selected"));
                    return;
                };
                if app.folder(&folder).is_some() {
                    if let Err(e) = super::check_target(app, &folder) {
                        app.error(t("Zielordner", "Target folder"), &e);
                        return;
                    }
                }
                if app.folder(&folder).is_none() {
                    app.error(t("Fehlende Informationen", "Missing information"), t("Es muss ein Verbindungstyp & ein Ordner gewählt werden", "A connection type and a folder must be selected"));
                    return;
                }
                self.target_folder = folder;
                self.target_proto = proto;
                self.start_import(ctx);
                self.page = 4;
            }
            _ => {}
        }
    }

    fn start_import(&mut self, ctx: &egui::Context) {
        let items: Vec<(String, String)> = self.computers.iter().filter(|c| c.2).map(|c| (c.0.clone(), c.1.clone())).collect();
        self.total = items.len();
        self.found.clear();
        self.log.clear();
        self.finished = false;
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        let (use_ip, use_fqdn) = (self.use_ip, self.use_fqdn);
        let domain = self.fqdn.trim().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        self.imp_rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            use std::net::ToSocketAddrs;
            // FQDN = Name + eingegebene Domäne; ohne Domäne dNSHostName
            let full = |name: &str, dns: &str| -> String {
                if !domain.is_empty() {
                    format!("{name}.{domain}")
                } else if !dns.is_empty() {
                    dns.to_string()
                } else {
                    name.to_string()
                }
            };
            let mut cancelled = false;
            for (name, dns) in items {
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
                let _ = tx.send(ImpMsg::Log(tf("Computer -> {}", "Computer -> {}", &[&name])));
                let target = if use_ip {
                    let _ = tx.send(ImpMsg::Log(t("DNS Namen auflösen", "Resolving DNS name").to_string()));
                    let host = full(&name, &dns);
                    let ip = (host.as_str(), 0).to_socket_addrs().ok().and_then(|mut it| it.find(|a| a.is_ipv4()).or_else(|| (host.as_str(), 0).to_socket_addrs().ok().and_then(|mut i| i.next())));
                    match ip {
                        Some(a) => {
                            let s = a.ip().to_string();
                            let _ = tx.send(ImpMsg::Log(tf("IP gefunden -> {}", "IP found -> {}", &[&s])));
                            s
                        }
                        None => {
                            let _ = tx.send(ImpMsg::Log(t("DNS Name konnte nicht aufgelöst werden", "DNS name could not be resolved").to_string()));
                            if use_fqdn { full(&name, &dns) } else { name.clone() }
                        }
                    }
                } else if use_fqdn {
                    full(&name, &dns)
                } else {
                    name.clone()
                };
                let _ = tx.send(ImpMsg::Create { name, target });
                ctx.request_repaint();
            }
            let _ = tx.send(ImpMsg::Finished { cancelled });
            ctx.request_repaint();
        });
    }

    fn page_login(&mut self, ui: &mut egui::Ui) {
        let w = 280.0;
        ui.label("FQDN");
        ui.add(egui::TextEdit::singleline(&mut self.fqdn).desired_width(w));
        ui.add_space(6.0);
        ui.label(t("Benutzername", "User name"));
        ui.add_enabled(!self.current, egui::TextEdit::singleline(&mut self.user).desired_width(w));
        ui.add_space(6.0);
        ui.label(t("Kennwort", "Password"));
        crate::ui_util::password_edit(ui, &mut self.pw, w, !self.current, None);
        ui.add_space(8.0);
        ui.checkbox(&mut self.current, t("Aktuelle Anmeldung verwenden", "Use current sign-in"));
    }

    fn page_ou(&mut self, ui: &mut egui::Ui, app: &App, ctx: &egui::Context) {
        let pal = app.pal;
        let dark = app.dark();
        let h = (ui.available_height() - 30.0).max(160.0);
        if self.root_rx.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t("Verbindung zum Active Directory...", "Connecting to Active Directory..."));
            });
        }
        if !self.ou_error.is_empty() {
            ui.colored_label(pal.danger, self.ou_error.as_str());
        }
        // sichtbare Zeilen sammeln
        let mut rows = Vec::new();
        let mut stack: Vec<usize> = if self.nodes.is_empty() { vec![] } else { vec![0] };
        while let Some(i) = stack.pop() {
            rows.push(i);
            let n = &self.nodes[i];
            if n.expanded {
                if let Some(ch) = &n.children {
                    for c in ch.iter().rev() {
                        stack.push(*c);
                    }
                }
            }
        }
        let mut toggle = None;
        let mut select = None;
        egui::Frame::new().fill(pal.input_bg).stroke(egui::Stroke::new(1.0, pal.border)).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::both().id_salt((self.id.as_str(), "ou")).max_height(h).min_scrolled_height(h).auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for i in rows {
                    let n = &self.nodes[i];
                    let has_kids = n.children.as_ref().map(|c| !c.is_empty()).unwrap_or(true);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        ui.add_space(n.depth as f32 * 16.0);
                        let (r, resp) = ui.allocate_exact_size(egui::vec2(14.0, 18.0), egui::Sense::click());
                        if has_kids {
                            crate::ui_util::name_button(&resp, &crate::mainui::fold_name(n.expanded, &n.name));
                            let c = r.center();
                            let col = ui.visuals().text_color();
                            let pts = if n.expanded {
                                vec![c + egui::vec2(-4.0, -2.0), c + egui::vec2(4.0, -2.0), c + egui::vec2(0.0, 3.0)]
                            } else {
                                vec![c + egui::vec2(-2.0, -4.0), c + egui::vec2(3.0, 0.0), c + egui::vec2(-2.0, 4.0)]
                            };
                            ui.painter().add(egui::Shape::convex_polygon(pts, col, egui::Stroke::NONE));
                            if resp.clicked() {
                                toggle = Some(i);
                            }
                        }
                        let (gr, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                        crate::icons::paint(ui.painter(), gr.shrink(1.0), if n.depth == 0 { Glyph::Network } else { Glyph::Folder }, dark);
                        let sel = self.sel_node == Some(i);
                        let lr = ui.selectable_label(sel, n.name.as_str());
                        if lr.clicked() {
                            select = Some(i);
                        }
                        if lr.double_clicked() && has_kids {
                            toggle = Some(i);
                        }
                        if n.loading {
                            ui.add(egui::Spinner::new().size(12.0));
                        }
                    });
                }
            });
        });
        if let Some(i) = select {
            self.sel_node = Some(i);
        }
        if let Some(i) = toggle {
            let exp = !self.nodes[i].expanded;
            self.nodes[i].expanded = exp;
            if exp {
                self.load_children(ctx, i);
            }
        }
    }

    fn page_computers(&mut self, ui: &mut egui::Ui, app: &App) {
        let pal = app.pal;
        if self.comp_rx.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t("Computer werden gesucht...", "Searching computers..."));
            });
        }
        if !self.comp_error.is_empty() {
            ui.colored_label(pal.danger, self.comp_error.as_str());
        }
        let h = (ui.available_height() - 34.0).max(150.0);
        let mut items: Vec<(String, bool)> = self.computers.iter().map(|c| (c.0.clone(), c.2)).collect();
        super::checked_list(ui, &pal, &format!("{}_comp", self.id), h, &mut items);
        for (c, (_, on)) in self.computers.iter_mut().zip(items) {
            c.2 = on;
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.checkbox(&mut self.all, t("Alle markieren", "Check all")).changed() {
                let v = self.all;
                for c in self.computers.iter_mut() {
                    c.2 = v;
                }
            }
            let n = self.computers.iter().filter(|c| c.2).count();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak(format!("{n} / {}", self.computers.len()));
            });
        });
    }

    fn page_settings(&mut self, ui: &mut egui::Ui, app: &App) {
        let pal = app.pal;
        let names: Vec<String> = self.computers.iter().filter(|c| c.2).map(|c| c.0.clone()).collect();
        ui.label(t("Gewählte Verbindungen", "Selected connections"));
        let h = (ui.available_height() - 170.0).max(90.0);
        super::plain_list(ui, &pal, &format!("{}_sel", self.id), h, &names, false);
        ui.add_space(8.0);
        let w = ui.available_width().min(320.0);
        ui.label(t("Zielordner", "Target folder"));
        let mut opts: Vec<(Option<String>, String)> = vec![(None, String::new())];
        opts.extend(super::folder_options(app).into_iter().map(|(id, p)| (Some(id), p)));
        crate::ui_util::combo(ui, (self.id.as_str(), "folder"), w, &mut self.folder, &opts);
        ui.add_space(6.0);
        ui.label(t("Verbindungsart", "Connection type"));
        let mut popts: Vec<(Option<Protocol>, String)> = vec![(None, String::new())];
        popts.extend(Protocol::ALL.iter().map(|p| (Some(*p), tk(p.label_key()).to_string())));
        crate::ui_util::combo(ui, (self.id.as_str(), "proto"), w, &mut self.proto, &popts);
        ui.add_space(8.0);
        if ui.checkbox(&mut self.use_ip, t("IP als Verbindungsziel verwenden", "Use IP as connection target")).changed() && self.use_ip {
            self.use_fqdn = false;
        }
        if ui.checkbox(&mut self.use_fqdn, t("FQDN als Verbindungsziel verwenden", "Use FQDN as connection target")).changed() && self.use_fqdn {
            self.use_ip = false;
        }
    }

    fn page_import(&mut self, ui: &mut egui::Ui, app: &App) {
        let pal = app.pal;
        let h = (ui.available_height() - 40.0).max(150.0);
        super::plain_list(ui, &pal, &format!("{}_log", self.id), h, &self.log, true);
        ui.add_space(8.0);
        let done = if self.finished { self.total } else { self.found.len() };
        let frac = if self.total == 0 { 1.0 } else { done as f32 / self.total as f32 };
        ui.add(egui::ProgressBar::new(frac).desired_height(16.0).text(format!("{done} / {}", self.total)));
    }
}

impl DialogView for AdImport {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        self.poll(app, ctx);
        let pal = app.pal;
        let heading = self.heading();
        let mut next = false;
        let mut cancel = false;
        let mut finish = false;
        let page = self.page;
        let importing = page == 4 && !self.finished;
        let id = self.id.clone();
        // Seiteninhalt braucht &App und &mut self, Fußzeile nur Flags
        let app_ref: &App = app;
        let out = {
            let this = &mut *self;
            wizard(
                ctx,
                &pal,
                &id,
                "Active Directory Import",
                Glyph::Users,
                page > 0 && page < 4,
                heading,
                |ui| match page {
                    0 => this.page_login(ui),
                    1 => this.page_ou(ui, app_ref, ctx),
                    2 => this.page_computers(ui, app_ref),
                    3 => this.page_settings(ui, app_ref),
                    _ => this.page_import(ui, app_ref),
                },
                |ui| {
                    let (main, main_on) = if page == 4 { (t("Fertig", "Finish"), !importing) } else { (t("Weiter", "Next"), true) };
                    let (go, stop) = wizard_buttons(ui, main, main_on, page < 4 || importing);
                    if stop {
                        cancel = true;
                    }
                    if go && page == 4 {
                        finish = true;
                    } else if go {
                        next = true;
                    }
                },
            )
        };
        if out.back && self.page > 0 && self.page < 4 {
            self.page -= 1;
        }
        if next {
            self.next(app, ctx);
        }
        if cancel || out.close {
            if importing {
                self.cancel.store(true, Ordering::Relaxed);
                if out.close {
                    return false;
                }
                return true;
            }
            return false;
        }
        !finish
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Das Kennwort steht nicht im Skript (Befehlszeile, Ereignisprotokoll), kommt aber an.
    #[test]
    fn password_only_in_environment() {
        let l = Ldap { server: String::new(), cred: Some(("DOM\\admin".into(), "Ge'heim\u{2019}$x".into())) };
        let script = format!("{}[string]($env:REMOTEJECT_AD_PW.Length)", l.prelude());
        assert!(!script.contains("heim") && !script.contains("admin"), "{script}");
        assert_eq!(l.run(&script).unwrap(), "10");
    }

    /// Eine OU mit `/` im Namen bleibt ein DN, der Schrägstrich trennt sonst den Server ab.
    #[test]
    fn slash_in_ou_is_escaped() {
        let mut l = Ldap { server: String::new(), cred: None };
        assert_eq!(l.path("OU=Einkauf/Lager,DC=firma,DC=test"), "LDAP://OU=Einkauf\\/Lager,DC=firma,DC=test");
        l.server = "firma.test".into();
        assert_eq!(l.path("OU=A\\;B,DC=firma"), "LDAP://firma.test/OU=A\\;B,DC=firma");
        assert_eq!(l.path(""), "LDAP://firma.test");
    }

    /// Alle oder keine: ohne Schreibrecht kommt der Fehler zurück und nichts bleibt.
    #[test]
    fn create_all_or_nothing() {
        let list = [("PC1".to_string(), "pc1".to_string()), ("PC2".to_string(), "pc2".to_string())];
        {
            let (_g, mut app) = crate::testutil::demo_app("adimport", None);
            create_all(&mut app, crate::model::ROOT_FOLDER, Protocol::Rdp, &list).unwrap();
            app.reload_all();
            assert_eq!(app.conns.iter().filter(|c| c.name == "PC1" || c.name == "PC2").count(), 2);
        }
        let (_g, mut app) = crate::testutil::demo_app("adimport", Some("leser"));
        let n = app.conns.len();
        assert!(create_all(&mut app, crate::model::ROOT_FOLDER, Protocol::Rdp, &list).is_err());
        assert!(app.conns.len() == n && app.new_dialogs.is_empty());
    }
}
