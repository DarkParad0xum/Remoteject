//! Plugin "Microsoft Remoteunterstützung": Computer im AD suchen und per
//! `msra.exe /offerRA` Remoteunterstützung anbieten.

use super::{json_rows, jstr, powershell, ps_quote, spawn};
use crate::app::{App, DialogView};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::ui_util;
use std::sync::mpsc::Receiver;

pub const KEY_NETBIOS: &str = "PluginMsraUseNetbios";
pub const KEY_WINDOWS_ONLY: &str = "PluginMsraWindowsOnly";

fn title() -> &'static str {
    t("Microsoft Remoteunterstützung", "Microsoft Remote Assistance")
}

/// Fenster "Client suchen".
pub fn open_search(app: &mut App) {
    app.open_dialog(Box::new(MsraSearch { term: String::new(), rows: Vec::new(), rx: None, error: String::new(), selected: None, searched: false, focus: true }));
}

/// Fenster "Konfigurieren".
pub fn open_config(app: &mut App) {
    let netbios = app.cfg_bool(KEY_NETBIOS);
    let windows_only = app.cfg_bool(KEY_WINDOWS_ONLY);
    app.open_dialog(Box::new(MsraConfig { netbios, windows_only }));
}

/// Remoteunterstützung für `target` anbieten.
pub fn offer(app: &mut App, target: &str) {
    offer_as(app, target, target, None);
}

/// Skript, das msra startet. `msra.exe` hat `uiAccess` im Manifest und lässt sich deshalb nicht direkt mit fremdem Konto
/// starten (Fehler 740), nur über die Shell aus einem Prozess, der schon so läuft.
fn start_script(exe: &str, args: &str) -> String {
    format!("Start-Process -FilePath {} -ArgumentList {}", ps_quote(exe), ps_quote(args))
}

/// Wie `offer`, im Logbuch steht statt des Ziels `name`. `cred`: Konto fürs Netz statt der Windows-Anmeldung.
pub fn offer_as(app: &mut App, target: &str, name: &str, cred: Option<&crate::wts::WtsCred>) {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let exe = std::path::Path::new(&root).join("System32").join("msra.exe");
    if !exe.exists() {
        app.error(title(), t("msra.exe nicht gefunden!", "msra.exe not found!"));
        return;
    }
    let (exe, args) = (exe.display().to_string(), format!("/offerRA {}", target.trim()));
    let started = match cred {
        Some(c) => crate::wts::run_as(c, &start_script(&exe, &args)),
        None => crate::winutil::shell_execute(&exe, &args, "", false, true).map(|_| ()),
    };
    match started {
        Ok(()) => app.log("Info", &format!("{} -> {}", title(), name), "Plugin.Msra"),
        Err(e) => app.error(title(), &e),
    }
}

#[derive(Clone)]
struct Row {
    cn: String,
    fqdn: String,
    last_logon: String,
    os: String,
    dn: String,
}

/// LDAP-Sonderzeichen maskieren; `*` bleibt als Platzhalter erlaubt.
fn ldap_escape(s: &str) -> String {
    let mut o = String::new();
    for ch in s.chars() {
        match ch {
            '\\' => o.push_str("\\5c"),
            '(' => o.push_str("\\28"),
            ')' => o.push_str("\\29"),
            '\0' => o.push_str("\\00"),
            c => o.push(c),
        }
    }
    o
}

fn search(term: &str, windows_only: bool) -> Result<Vec<Row>, String> {
    let mut filter = format!("(&(objectCategory=computer)(name=*{}*)", ldap_escape(term.trim()));
    if windows_only {
        filter.push_str("(operatingSystem=Windows*)");
    }
    filter.push(')');
    let script = format!(
        "function P($x, [string]$n) {{ $v = $x.Properties[$n]; if ($v -and $v.Count -gt 0) {{ $v[0] }} else {{ $null }} }}\n\
         $rd = [adsi]'LDAP://RootDSE'; $rd.RefreshCache(); $nc = $rd.Properties['defaultNamingContext'].Value\n\
         $s = New-Object DirectoryServices.DirectorySearcher([adsi](\"LDAP://$nc\"))\n\
         $s.Filter = {}\n\
         $s.PageSize = 1000\n\
         foreach ($n in 'cn','dNSHostName','lastLogonTimestamp','operatingSystem','distinguishedName') {{ [void]$s.PropertiesToLoad.Add($n) }}\n\
         $r = @(foreach ($x in $s.FindAll()) {{\n\
           $ll = P $x 'lastlogontimestamp'\n\
           $lls = if ($ll) {{ [DateTime]::FromFileTime([long]$ll).ToString('dd.MM.yyyy HH:mm:ss') }} else {{ '' }}\n\
           [pscustomobject]@{{ cn = [string](P $x 'cn'); fqdn = [string](P $x 'dnshostname'); ll = $lls; os = [string](P $x 'operatingsystem'); dn = [string](P $x 'distinguishedname') }} }})\n\
         ConvertTo-Json -InputObject $r -Compress",
        ps_quote(&filter)
    );
    let out = powershell(&script)?;
    let mut v: Vec<Row> = json_rows(&out)
        .iter()
        .map(|m| Row { cn: jstr(m, "cn"), fqdn: jstr(m, "fqdn"), last_logon: jstr(m, "ll"), os: jstr(m, "os"), dn: jstr(m, "dn") })
        .collect();
    v.sort_by(|a, b| crate::app::natural_cmp(&a.cn, &b.cn));
    Ok(v)
}

struct MsraSearch {
    term: String,
    rows: Vec<Row>,
    rx: Option<Receiver<Result<Vec<Row>, String>>>,
    error: String,
    selected: Option<usize>,
    searched: bool,
    focus: bool,
}

impl MsraSearch {
    fn start(&mut self, app: &App) {
        if self.rx.is_some() {
            return;
        }
        let term = self.term.clone();
        let win = app.cfg_bool(KEY_WINDOWS_ONLY);
        self.error.clear();
        self.selected = None;
        self.rx = Some(spawn(&app.ctx, move || search(&term, win)));
    }

    fn target(app: &App, r: &Row) -> String {
        if app.cfg_bool(KEY_NETBIOS) || r.fqdn.is_empty() {
            r.cn.clone()
        } else {
            r.fqdn.clone()
        }
    }
}

impl DialogView for MsraSearch {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if let Some(rx) = &self.rx {
            if let Ok(r) = rx.try_recv() {
                self.rx = None;
                self.searched = true;
                match r {
                    Ok(v) => self.rows = v,
                    Err(e) => {
                        self.rows.clear();
                        self.error = e;
                    }
                }
            }
        }
        let mut open = true;
        let mut keep = true;
        let mut offer_to: Option<String> = None;
        let pal = app.pal;
        let title = format!("{} - {}", title(), t("Client suchen", "Find client"));
        ui_util::dialog_window(ctx, "msra_search", Glyph::Help, &title, egui::vec2(820.0, 480.0), &mut open, |ui| {
            ui.horizontal(|ui| {
                ui.label(t("Suche", "Search"));
                let r = ui.add(egui::TextEdit::singleline(&mut self.term).desired_width(260.0).hint_text(t("Computername", "Computer name")));
                if self.focus {
                    r.request_focus();
                    self.focus = false;
                }
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui_util::icon_button(ui, Glyph::Search, t("Suchen", "Search"), self.rx.is_none()).clicked() || enter {
                    self.start(app);
                }
                if self.rx.is_some() {
                    ui.spinner();
                }
            });
            if !self.error.is_empty() {
                ui.colored_label(pal.danger, self.error.as_str());
            }
            ui.add_space(4.0);
            let cols = ui_util::col_widths(ui.available_width(), &[1.0, 1.6, 1.1, 1.5, 2.6]);
            ui_util::grid_header(
                ui,
                &pal,
                &[
                    ("NetBios", cols[0]),
                    ("FQDN", cols[1]),
                    (t("Letzter Login", "Last logon"), cols[2]),
                    (t("Betriebssystem", "Operating system"), cols[3]),
                    ("Distinguished Name", cols[4]),
                ],
            );
            let h = (ui.available_height() - 36.0).max(120.0);
            egui::ScrollArea::vertical().id_salt("msra_rows").max_height(h).min_scrolled_height(h).auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, r) in self.rows.iter().enumerate() {
                    let cells = [
                        (r.cn.clone(), cols[0]),
                        (r.fqdn.clone(), cols[1]),
                        (r.last_logon.clone(), cols[2]),
                        (r.os.clone(), cols[3]),
                        (r.dn.clone(), cols[4]),
                    ];
                    let resp = ui_util::grid_row(ui, &pal, self.selected == Some(i), &cells, &[]);
                    if resp.clicked() {
                        self.selected = Some(i);
                    }
                    if resp.double_clicked() {
                        offer_to = Some(Self::target(app, r));
                    }
                    let tgt = Self::target(app, r);
                    resp.context_menu(|ui| {
                        if crate::mainui::mi(ui, Glyph::Help, t("Remoteunterstützung anbieten", "Offer remote assistance")) {
                            offer_to = Some(tgt.clone());
                        }
                    });
                }
                if self.searched && self.rows.is_empty() && self.error.is_empty() {
                    ui.add_space(6.0);
                    ui.weak(t("Keine Computer gefunden.", "No computers found."));
                }
            });
            ui.add_space(6.0);
            ui_util::footer_right(ui, |ui| {
                if ui_util::icon_button(ui, Glyph::Exit, t("Schließen", "Close"), true).clicked() {
                    keep = false;
                }
                let sel = self.selected.and_then(|i| self.rows.get(i)).map(|r| Self::target(app, r));
                if ui_util::why(ui_util::icon_button_w(ui, Glyph::Help, t("Remoteunterstützung anbieten", "Offer remote assistance"), sel.is_some(), 120.0), sel.is_none().then(|| t("Erst einen Rechner in der Liste auswählen.", "Select a computer in the list first."))).clicked() {
                    offer_to = sel;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if !self.rows.is_empty() {
                        ui.weak(tf("{} Einträge", "{} entries", &[&self.rows.len().to_string()]));
                    }
                });
            });
        });
        if let Some(target) = offer_to {
            offer(app, &target);
        }
        keep && open
    }
}

struct MsraConfig {
    netbios: bool,
    windows_only: bool,
}

impl DialogView for MsraConfig {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut open = true;
        let mut keep = true;
        let title = format!("{} - {}", title(), t("Konfigurieren", "Configure"));
        ui_util::dialog_window(ctx, "msra_config", Glyph::Wrench, &title, egui::vec2(380.0, 170.0), &mut open, |ui| {
            ui_util::group_box(ui, t("Optionen", "Options"), |ui| {
                ui.checkbox(&mut self.netbios, t("Netbios Name statt FQDN verwenden", "Use NetBIOS name instead of FQDN"));
                ui.checkbox(&mut self.windows_only, t("Nur Windows Systeme anzeigen", "Show Windows systems only"));
            });
            ui.add_space(10.0);
            ui_util::footer_right(ui, |ui| {
                if ui_util::icon_button(ui, Glyph::Cancel, t("Abbrechen", "Cancel"), true).clicked() {
                    keep = false;
                }
                if ui_util::icon_button(ui, Glyph::Save, t("Speichern", "Save"), true).clicked() {
                    app.set_cfg_bool(KEY_NETBIOS, self.netbios);
                    app.set_cfg_bool(KEY_WINDOWS_ONLY, self.windows_only);
                    keep = false;
                }
            });
        });
        keep && open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Echter Start mit einem erfundenen Netzwerkkonto zu einem PC, den es nicht gibt, nur von Hand: das Fenster von msra
    /// muss aufgehen (direkt käme Fehler 740).
    #[test]
    #[ignore]
    fn starts_with_other_account() {
        let exe = crate::winutil::system_file("msra.exe").display().to_string();
        let c = crate::wts::WtsCred { user: "niemand".into(), domain: "PRUEFUNG".into(), password: "x".into() };
        crate::wts::run_as(&c, &start_script(&exe, "/offerRA rdpm-test.invalid")).unwrap();
    }

    #[test]
    fn start_script_is_quoted() {
        assert_eq!(start_script("C:\\W\\msra.exe", "/offerRA pc-1 \"FIRMA\\o'neil:1\""), "Start-Process -FilePath 'C:\\W\\msra.exe' -ArgumentList '/offerRA pc-1 \"FIRMA\\o''neil:1\"'");
    }
}
