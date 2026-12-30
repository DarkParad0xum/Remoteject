//! Liste der bekannten Datenbanken (`databases.json` im Datenordner) und welche aktiv ist.
//! Der Anzeigename steht in der Datenbank selbst; hier liegt nur eine Kopie für das Dropdown,
//! damit nicht jede Datei zum Anzeigen geöffnet werden muss. Dazu Konto und Pfad der
//! Schlüsseldatei für die Anmeldung, nie deren Inhalt.

use crate::i18n::tf;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const FILE: &str = "databases.json";
/// AppSettings-Schlüssel für den Anzeigenamen
pub const NAME_KEY: &str = "DatabaseName";
/// Wie der Name in der Datenbank selbst (Datenbank-Einstellungen), "0" bei den Rechten heißt gesperrt
pub const DESCRIPTION_KEY: &str = "Description";
pub const POLICY_REVEAL_KEY: &str = "PolicyReveal";
pub const POLICY_LOGIN_KEY: &str = "PolicyOwnLogin";
/// Programme holen Updates vom Remoteject-Server, "0" = bekommen keine
pub const UPDATES_KEY: &str = "UpdateService";
/// OUs (DN, je Zeile eine), deren Computer unter "Remotehilfe" im Baum stehen, leer = keine
pub const REMOTE_HELP_KEY: &str = "RemoteHelpOu";
/// Alle so viele Sekunden fragt die Remotehilfe die Computer neu (`remotehelp::every`)
pub const REMOTE_HELP_SECS_KEY: &str = "RemoteHelpSeconds";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    /// Pfad der Datei; relativ = im Datenordner (bleibt portabel beim Verschieben des Ordners)
    pub path: String,
    #[serde(default)]
    pub name: String,
    /// Zuletzt angemeldetes Konto
    #[serde(default)]
    pub user: String,
    /// Pfad der Schlüsseldatei, leer = keine
    #[serde(default)]
    pub keyfile: String,
    /// Zuletzt aktiv geworden (Unix-Sekunden), 0 = noch nie
    #[serde(default)]
    pub last_used: i64,
    /// Kennung (`db_id`) der Datenbank, deren Kontoschlüssel für diesen Eintrag in
    /// `remember.json` gemerkt wurde. Nur die Kennung, nie der Schlüssel. Weicht die Datei davon
    /// ab, wurde sie getauscht; "Aus Liste entfernen" findet den Schlüssel auch ohne Datei.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remembered_id: Option<String>,
    /// Server-Adresse "https://host/db/name" (Port nur, wenn eingegeben, etwa
    /// "https://host:8444/db/name"), leer = Datei. Bei einem Server-Eintrag ist
    /// `path` die Cache-Kopie relativ zum Datenordner (`server::remote::cache_path`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    // Das OTP-Ticket des Servers steht nicht hier (diese Datei wandert mit Portabel und
    // Roaming-Profil), sondern gemerkt in `remember.json`, sonst nur im Speicher. Ein
    // `otp_ticket` aus einer Vorabversion wird beim Laden übergangen und nie wieder geschrieben.
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Registry {
    #[serde(default)]
    pub active: usize,
    #[serde(default)]
    pub list: Vec<Entry>,
    /// Datei > Schließen: keine Datenbank geöffnet, auch beim nächsten Start nicht. `active`
    /// bleibt dann die zuletzt aktive. Bei leerer Liste immer gesetzt.
    #[serde(default)]
    pub closed: bool,
    /// Gesperrte Datenbank: gilt auch über einen Neustart. Solange öffnet keine Datenbank mit dem
    /// gemerkten Schlüssel. Gelöscht nur durch Entsperren oder Anmelden genau dieser Datenbank oder
    /// "Aus Liste entfernen" ihres Eintrags. Ein `true`/`false` aus einer Vorabversion gilt als
    /// nicht gesperrt.
    /// Klartext mit Absicht: wer diese Datei ändern kann, kommt als derselbe Windows-Benutzer auch an DPAPI.
    #[serde(default, deserialize_with = "locked_or_none", skip_serializing_if = "Option::is_none")]
    pub locked: Option<Locked>,
    /// Oberfläche unabhängig von einer Datenbank. `GLOBAL_KEYS` (Menü Ansicht) stehen nie in einer
    /// Datenbank, nur hier: so gelten sie vor der Anmeldung und ohne Datenbank, nach der Anmeldung
    /// kommt die Ansicht aus dem Konto (`ACCOUNT_VIEW_KEYS`) und wird hierher gespiegelt.
    /// `UI_KEYS`: Stand der zuletzt aktiven Datenbank, ohne
    /// offene Datenbank die dort geänderten Werte; gelten beim Start ohne Datenbank und vor der
    /// Anmeldung, eine Datenbank bringt ihre eigenen mit.
    #[serde(default)]
    pub ui: std::collections::BTreeMap<String, String>,
    /// Bestätigte Fingerabdrücke der Server-Zertifikate, Schlüssel ist die Server-Adresse
    /// `https://host:port` (`ServerTarget::host_id`). Steht hier einer, gilt nur er.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub known_hosts: std::collections::BTreeMap<String, String>,
    /// Bestätigte Fingerabdrücke der VNC-Server, die sich mit einem Schlüssel ausweisen (eingebauter
    /// Viewer), Schlüssel ist "host:port" in Kleinbuchstaben (`VncTab::host_id`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub vnc_hosts: std::collections::BTreeMap<String, String>,
    /// Dateitransfer: bestätigte Fingerabdrücke von TLS-Zertifikaten ohne bekannte
    /// Zertifizierungsstelle, Schlüssel ist "host:port" (`TransferTab::host_id`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tls_hosts: std::collections::BTreeMap<String, String>,
    /// Zugelassene Befehlszeilen von Verbindungen der Art Externe Anwendung (`session::Consent::id`), je PC
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub allowed_programs: std::collections::BTreeSet<String>,
    /// Dateitransfer: zuletzt benutzter Ordner auf diesem PC
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_dir: Option<String>,
    /// Optionen > SSH-Schlüssel (`tabs::ssh_keys`): weitere Schlüsselordner neben
    /// `%USERPROFILE%\.ssh`, je PC
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_folders: Vec<String>,
    /// Optionen > SSH-Schlüssel: Spaltenbreiten je Reiter (Schlüssel, config, Bekannte Hosts)
    /// als Anteile der Breite, je PC
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_columns: Option<Vec<Vec<f32>>>,
    /// Die Datei war da, ließ sich aber nicht lesen: `save` verweigert dann, sonst ersetzte eine
    /// leere Liste die alte. Aufgehoben durch `set_aside`.
    #[serde(skip)]
    pub unreadable: Option<String>,
}

/// Welche Datenbank gesperrt ist: ihre Kennung und der Pfad ihres Eintrags (wie in `Entry::path`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Locked {
    pub db_id: String,
    pub path: String,
}

/// `locked` lesen; was kein `Locked` ist (etwa `true`/`false` einer Vorabversion), gilt als nicht gesperrt.
fn locked_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Locked>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

/// AppSettings des Menüs Ansicht samt Einträgen und Reihenfolge der Werkzeugleiste
/// (`mainui::TOOLBAR_KEYS`, `ToolbarOrder`) und die Updates: stehen in `databases.json`, nie in
/// einer Datenbank, und gelten so vor der Anmeldung und ohne Datenbank. Nach der Anmeldung kommt
/// die wandernde Ansicht (`ACCOUNT_VIEW_KEYS`) aus dem Konto und wird zurückgespiegelt; der Rest
/// (Design, Theme, Sprache, Schriften, Updates) gilt für das ganze Programm.
pub const GLOBAL_KEYS: &[&str] = &[
    "Design",
    "Look",
    "Gloss",
    "TextSize",
    "Language",
    "ShowStatusStrip",
    "ShowToolbar",
    "ShowResolution",
    "UiFont",
    "TreeFont",
    "AllowEndUserDocking",
    "ShowActiveConnInTitle",
    "MenuInTitleBar",
    "SingleMenuButton",
    "LockWindowSize",
    "ToolbarSearch",
    "ToolbarNewConnection",
    "ToolbarNewFolder",
    "ToolbarOverview",
    "ToolbarLock",
    "ToolbarUsers",
    "ToolbarOptions",
    "ToolbarSettings",
    "ToolbarCredentials",
    "ToolbarQuickConnect",
    "ToolbarOtp",
    "ToolbarSshKeys",
    "ToolbarLog",
    "ToolbarSrvLog",
    "ToolbarAudit",
    "ToolbarScreenshot",
    "ToolbarTabSwap",
    "ToolbarOrder",
    "ToolbarLabels",
    "ToolbarSize",
    // Ansicht > Infobereich: über oder unter dem Verbindungsbaum
    "InfoPanelPosition",
    // Reihenfolge der Abschnitte im Baum (`sections`). Die Schalter ...Position darunter gelten nur, solange sie leer ist
    "TreeSections",
    // Ansicht > Favoriten, Persönlicher Bereich, RustDesk und Remotehilfe: anzeigen
    "ShowFavorites",
    "FavoritesPosition",
    "ShowPersonal",
    "PersonalPosition",
    "ShowRustDesk",
    "RustDeskPosition",
    "ShowRemoteHelp",
    "RemoteHelpPosition",
    // Updates je PC (`dialogs::update`): automatisch prüfen ("0" = aus) und letzte erfolgreiche Prüfung
    "UpdateCheck",
    "UpdateLast",
    // Eigene Adresse der Releases, Benutzer und Passwort (für dieses Windows-Konto verschlüsselt)
    "UpdateUrl",
    "UpdateUser",
    "UpdatePass",
    // Größe des Einstellungsfensters
    "SettingsSize",
    "SettingsTree",
    "GroupSettingsSize",
    "GroupSettingsTree",
    "GroupCredentialsSize",
    "GroupCredentialsTree",
    "UsersSize",
    "UsersTree",
    "DbSettingsSize",
    "DbSettingsTree",
];

/// AppSettings aus den Optionen, die mit dem Konto wandern (`Prefs::options`), lokal gespiegelt.
/// Pfade, Sicherung, Logbuch und was vom Rechner abhängt (`ShowRequirementsCheck`) bleiben am PC.
pub const ACCOUNT_OPTION_KEYS: &[&str] = &[
    "ShowOverviewOnStart",
    "ShowOverviewInTree",
    "ShowTargetInTree",
    "TreeSortingMode",
    "WarningOnClose",
    "WarnLogoff",
    "AllowMultiConnections",
    "AllowEditOpenConn",
    "StartOpenConnections",
    "SearchDescription",
    "SearchAdditionData",
    "PingIpv4",
    "RestoreFolderState",
    "ReconnectTime",
    "TabNamePrefix",
    "TabSwapTime",
    "DefaultProtocol",
    "QuickConnectType",
    "QuickConnectSettings",
    "QuickConnectCredentials",
    "QuickConnectLabel",
    "AutoIdleLock",
    "AutoLockIdleTime",
    "UseTrayIcon",
    "MinimizeToTray",
    "ScreenshotName",
];

/// Ansicht, die mit dem Konto wandert (`Prefs::view`), Teilmenge von `GLOBAL_KEYS`, gespiegelt
/// nach `databases.json`. Design, Sprache, Schriften und Updates bleiben am PC.
pub const ACCOUNT_VIEW_KEYS: &[&str] = &[
    "ShowStatusStrip",
    "ShowToolbar",
    "ShowResolution",
    "ToolbarSearch",
    "ToolbarNewConnection",
    "ToolbarNewFolder",
    "ToolbarOverview",
    "ToolbarLock",
    "ToolbarUsers",
    "ToolbarOptions",
    "ToolbarSettings",
    "ToolbarCredentials",
    "ToolbarQuickConnect",
    "ToolbarOtp",
    "ToolbarSshKeys",
    "ToolbarLog",
    "ToolbarSrvLog",
    "ToolbarAudit",
    "ToolbarScreenshot",
    "ToolbarTabSwap",
    "ToolbarOrder",
    "ToolbarLabels",
    "ToolbarSize",
    "InfoPanelPosition",
    "TreeSections",
    "ShowFavorites",
    "FavoritesPosition",
    "ShowPersonal",
    "PersonalPosition",
    "ShowRustDesk",
    "RustDeskPosition",
    "ShowRemoteHelp",
    "RemoteHelpPosition",
    "AllowEndUserDocking",
    "ShowActiveConnInTitle",
    "MenuInTitleBar",
    "SingleMenuButton",
    "LockWindowSize",
];

/// AppSettings zu Fenster und Baum: je Datenbank, die zuletzt benutzten gelten ohne Datenbank.
pub const UI_KEYS: [&str; 6] = ["MainFormSize", "MainFormPlace", "MainFormState", "TreeWidth", "MainToolbar", "ConnectionTreeState"];

/// Absoluter Pfad zu einem Pfad wie in `Entry::path` (relativ = im Datenordner `dir`).
fn resolve(path: &str, dir: &Path) -> PathBuf {
    let p = PathBuf::from(path);
    if p.is_absolute() {
        p
    } else {
        dir.join(p)
    }
}

impl Entry {
    /// Absoluter Pfad der Datei; bei einer Datenbank auf dem Server ihre Cache-Kopie
    pub fn file(&self, dir: &Path) -> PathBuf {
        if self.is_server() {
            return crate::server::remote::cache_path(dir, &self.url);
        }
        resolve(&self.path, dir)
    }

    /// Datenbank auf dem Server
    pub fn is_server(&self) -> bool {
        !self.url.is_empty()
    }
}

impl Locked {
    /// Absoluter Pfad der gesperrten Datei
    pub fn file(&self, dir: &Path) -> PathBuf {
        resolve(&self.path, dir)
    }
}

/// Einträge des alten Formats (`kind` mit einem anderen Wert als "team", etwa "local" für eine
/// `.db3`) aus der gelesenen Liste nehmen. `active` zeigt danach auf denselben Eintrag, falls er
/// bleibt, sonst auf den ersten.
fn drop_old_entries(mut v: serde_json::Value) -> serde_json::Value {
    let active = v.get("active").and_then(serde_json::Value::as_u64).unwrap_or(0) as usize;
    let Some(list) = v.get_mut("list").and_then(serde_json::Value::as_array_mut) else { return v };
    let keep = |e: &serde_json::Value| e.get("kind").and_then(serde_json::Value::as_str).is_none_or(|k| k == "team");
    let active = if list.get(active).is_some_and(keep) { list.iter().take(active).filter(|e| keep(e)).count() } else { 0 };
    list.retain(keep);
    v["active"] = active.into();
    v
}

/// `databases.json` lesen, ohne Datei die leere Liste. Hält ein anderes Programm sie kurz fest
/// (Virenscanner, Sicherung), noch ein paar Versuche.
fn read_list(file: &Path) -> Result<Registry, String> {
    let mut tries = 0;
    let bytes = loop {
        match std::fs::read(file) {
            Ok(b) => break b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Registry::default()),
            Err(_) if tries < 5 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    serde_json::from_value(drop_old_entries(v)).map_err(|e| e.to_string())
}

impl Registry {
    /// Liste aus dem Datenordner. Fehlt sie oder bleibt nichts darin, ist keine Datenbank
    /// geöffnet (Startbildschirm), angelegt wird nichts. Ist sie unlesbar, ebenso, dazu steht der
    /// Grund in `unreadable`.
    pub fn load(dir: &Path) -> Registry {
        let mut r = match read_list(&dir.join(FILE)) {
            Ok(r) => r,
            Err(e) => Registry { unreadable: Some(e), ..Default::default() },
        };
        if r.active >= r.list.len() {
            r.active = 0;
        }
        if r.list.is_empty() {
            r.closed = true;
        }
        r
    }

    /// Beim Programmstart: eine unlesbare Liste (`unreadable`) als `databases.json.defekt-<Zeit>`
    /// beiseitelegen, damit eine neue entstehen kann. Liefert die Meldung für den Benutzer. Lässt
    /// sie sich nicht umbenennen, bleibt sie stehen und `save` verweigert weiter.
    pub fn set_aside(&mut self, dir: &Path) -> Option<String> {
        let reason = self.unreadable.clone()?;
        let stem = format!("{FILE}.defekt-{}", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"));
        let mut to = dir.join(&stem);
        let mut n = 2;
        while to.exists() {
            to = dir.join(format!("{stem}_{n}"));
            n += 1;
        }
        Some(match std::fs::rename(dir.join(FILE), &to) {
            Ok(()) => {
                self.unreadable = None;
                tf(
                    "Die Liste der Datenbanken (databases.json) ließ sich nicht lesen, das Programm beginnt mit einer leeren Liste. Die Datenbanken selbst sind davon nicht betroffen, sie lassen sich über Datei > Öffnen wieder aufnehmen.\n\nDie alte Liste liegt hier:\n{}\n\n{}",
                    "The list of databases (databases.json) could not be read, the program starts with an empty list. The databases themselves are not affected, add them again with File > Open.\n\nThe old list is here:\n{}\n\n{}",
                    &[&to.display().to_string(), &reason],
                )
            }
            Err(e) => tf(
                "Die Liste der Datenbanken lässt sich nicht lesen:\n{}\n\nSie bleibt unverändert, bis zum nächsten Start speichert das Programm nichts darin.\n\n{}\n{}",
                "The list of databases cannot be read:\n{}\n\nIt stays unchanged, the program saves nothing to it until the next start.\n\n{}\n{}",
                &[&dir.join(FILE).display().to_string(), &reason, &e.to_string()],
            ),
        })
    }

    /// Schreibt `databases.json` erst daneben, dann umbenannt (wie `Remembered::save`): ein
    /// Absturz beim Schreiben hinterlässt nie eine halbe Liste. Eine unlesbare wird nie ersetzt.
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        use std::io::Write;
        if let Some(e) = &self.unreadable {
            return Err(e.clone());
        }
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::File::create(&tmp)
            .and_then(|mut f| {
                f.write_all(&json)?;
                // Ohne das stünde nach einem Stromausfall womöglich der neue Name über leeren Daten
                f.sync_all()
            })
            .and_then(|_| crate::winutil::replace_file(&tmp, &dir.join(FILE)))
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                e.to_string()
            })
    }

    /// Index des Eintrags zu dieser Datei, falls bekannt
    pub fn find(&self, file: &Path, dir: &Path) -> Option<usize> {
        let want = normalize(file);
        self.list.iter().position(|e| normalize(&e.file(dir)) == want)
    }

    /// Datei aufnehmen (oder den vorhandenen Eintrag nehmen), Name, Konto und Schlüsseldatei
    /// setzen und den Index liefern
    pub fn add(&mut self, file: &Path, name: &str, user: &str, keyfile: &str, dir: &Path) -> usize {
        let i = match self.find(file, dir) {
            Some(i) => i,
            None => {
                let rel = file.strip_prefix(dir).map(Path::to_path_buf).unwrap_or_else(|_| file.to_path_buf());
                self.list.push(Entry { path: rel.display().to_string(), name: String::new(), user: String::new(), keyfile: String::new(), last_used: 0, remembered_id: None, url: String::new() });
                self.list.len() - 1
            }
        };
        let e = &mut self.list[i];
        e.name = name.to_string();
        e.user = user.to_string();
        e.keyfile = keyfile.to_string();
        i
    }

    /// Datenbank auf dem Server aufnehmen (oder den Eintrag mit derselben Adresse nehmen), Name und
    /// Konto setzen und den Index liefern. Als Pfad steht die Cache-Kopie relativ zum Datenordner
    /// darin, so zeigen Sperre und Suche nach der Datei auf sie.
    pub fn add_server(&mut self, url: &str, name: &str, user: &str) -> usize {
        let i = match self.list.iter().position(|e| e.url == url) {
            Some(i) => i,
            None => {
                let path = crate::server::remote::cache_path(Path::new(""), url).display().to_string();
                self.list.push(Entry { path, name: String::new(), user: String::new(), keyfile: String::new(), last_used: 0, remembered_id: None, url: url.to_string() });
                self.list.len() - 1
            }
        };
        let e = &mut self.list[i];
        e.name = name.to_string();
        e.user = user.to_string();
        i
    }

    /// Eintrag entfernen (die Datei bleibt liegen). Die aktive Datenbank lässt sich nur entfernen,
    /// wenn keine geöffnet ist.
    pub fn remove(&mut self, i: usize) -> bool {
        if !self.removable(i) {
            return false;
        }
        self.list.remove(i);
        if self.active > i {
            self.active -= 1;
        }
        if self.active >= self.list.len() {
            self.active = 0;
        }
        true
    }

    /// Lässt sich Eintrag `i` aus der Liste nehmen? (siehe `remove`)
    pub fn removable(&self, i: usize) -> bool {
        i < self.list.len() && (i != self.active || self.closed)
    }

    /// Eintrag `i` ist eben aktiv geworden: Zeit merken, `closed` aufheben.
    pub fn touch(&mut self, i: usize) {
        if let Some(e) = self.list.get_mut(i) {
            e.last_used = chrono::Utc::now().timestamp();
        }
        self.closed = false;
    }

    /// Zuletzt verwendete Datenbanken, neueste zuerst, höchstens `n`: ohne die aktive (außer es
    /// ist keine geöffnet) und ohne nie benutzte.
    pub fn recent(&self, n: usize) -> Vec<usize> {
        let mut v: Vec<usize> = (0..self.list.len()).filter(|&i| self.list[i].last_used > 0 && (self.closed || i != self.active)).collect();
        v.sort_by(|a, b| self.list[*b].last_used.cmp(&self.list[*a].last_used));
        v.truncate(n);
        v
    }
}

/// Zeigen beide Pfade auf dieselbe Datei? (ohne Groß/Klein, auch wenn sie noch fehlt)
pub fn same_file(a: &Path, b: &Path) -> bool {
    normalize(a) == normalize(b)
}

fn normalize(p: &Path) -> String {
    let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    p.display().to_string().to_lowercase()
}

/// Name, solange in der Datenbank keiner steht: der Dateiname, ohne ihn "Standard"
pub fn default_name(file: &Path) -> String {
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if stem.is_empty() {
        "Standard".into()
    } else {
        stem.to_string()
    }
}

/// Dateiname ohne Endung aus einem Namen: unzulässige Zeichen werden zu `_`, ohne Namen
/// "Datenbank".
pub fn safe_stem(name: &str) -> String {
    let clean: String = name.chars().map(|c| if c.is_alphanumeric() || " -_.()".contains(c) { c } else { '_' }).collect();
    let stem = clean.trim().trim_matches('.').trim().to_string();
    if stem.is_empty() {
        "Datenbank".into()
    } else {
        stem
    }
}

/// Datei für eine neue Datenbank im Ordner `dir` aus ihrem Namen (`safe_stem`). Gibt es die Datei
/// schon, mit Zähler (`Name (2).rdpdb` usw.), damit nichts überschrieben wird.
pub fn new_file_for(name: &str, dir: &Path) -> PathBuf {
    let ext = crate::dbfile::file::EXT;
    let stem = safe_stem(name);
    let mut p = dir.join(format!("{stem}.{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_file_numbers() {
        let dir = std::env::temp_dir().join(format!("rdpm-reg-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = new_file_for("Kunde A/B", &dir);
        assert_eq!(f, dir.join("Kunde A_B.rdpdb"));
        std::fs::write(&f, b"x").unwrap();
        assert_eq!(new_file_for("Kunde A/B", &dir), dir.join("Kunde A_B (2).rdpdb"));
        std::fs::write(dir.join("Kunde A_B (2).rdpdb"), b"x").unwrap();
        assert_eq!(new_file_for("Kunde A/B", &dir), dir.join("Kunde A_B (3).rdpdb"));
        assert_eq!(new_file_for(" .. ", &dir), dir.join("Datenbank.rdpdb"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ein `otp_ticket` aus einer Vorabversion: die Liste lädt trotzdem, und gespeichert steht
    /// kein Ticket mehr darin.
    #[test]
    fn old_otp_ticket_is_ignored_and_never_written() {
        let dir = std::env::temp_dir().join(format!("rdpm-reg-ticket-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = r#"{"active":0,"list":[{"path":"cache\\x.rdpdb","user":"admin","url":"https://srv/db/team","otp_ticket":"altes-ticket"}]}"#;
        std::fs::write(dir.join(FILE), old).unwrap();
        let r = Registry::load(&dir);
        assert_eq!(r.list.len(), 1, "geladen trotz Ticket");
        assert_eq!(r.list[0].url, "https://srv/db/team");
        r.save(&dir).unwrap();
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(!text.contains("otp_ticket") && !text.contains("altes-ticket"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registry_add_remove() {
        let dir = std::env::temp_dir().join(format!("rdpm-reg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut r = Registry::load(&dir);
        assert!(r.list.is_empty() && r.closed, "ohne databases.json keine Datenbank");

        let f = dir.join("Kunde A.rdpdb");
        assert_eq!(r.add(&f, "Kunde A", "", "", &dir), 0);
        assert_eq!(r.list[0].path, "Kunde A.rdpdb", "im Datenordner relativ");
        let t = r.add(&dir.join("IT.rdpdb"), "IT", "admin", r"D:\Stick\admin.key", &dir);
        assert_eq!(t, 1);
        assert_eq!(r.add(&f, "Neu", "", "", &dir), 0, "gleiche Datei nicht doppelt");
        assert_eq!(r.list[0].name, "Neu");
        r.closed = false;
        r.save(&dir).unwrap();
        let back = Registry::load(&dir);
        assert_eq!(back, r);
        assert_eq!((back.list[1].user.as_str(), back.list[1].keyfile.as_str()), ("admin", r"D:\Stick\admin.key"));
        assert!(!String::from_utf8(std::fs::read(dir.join(FILE)).unwrap()).unwrap().contains("kind"));
        // Ältere databases.json ohne Konto und Schlüsseldatei bleiben lesbar
        std::fs::write(dir.join(FILE), r#"{"active":0,"list":[{"kind":"team","path":"a.rdpdb","name":"A"}]}"#).unwrap();
        assert_eq!(Registry::load(&dir).list[0].user, "");

        assert!(!r.remove(0), "aktive bleibt");
        assert!(r.remove(1));
        r.closed = true;
        assert!(r.remove(0), "ohne offene Datenbank auch der letzte Eintrag");
        assert!(r.list.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Einträge des alten Formats (`kind` "local") fallen beim Laden weg, `active` zeigt danach
    /// auf einen gültigen Eintrag; bleibt keiner, ist keine Datenbank geöffnet.
    #[test]
    fn drops_old_local_entries() {
        let dir = std::env::temp_dir().join(format!("rdpm-reg-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), r#"{"active":1,"list":[{"kind":"local","path":"a.db3","name":"A"},{"kind":"team","path":"b.rdpdb","name":"B"}]}"#).unwrap();
        let r = Registry::load(&dir);
        assert_eq!(r.list.len(), 1);
        assert_eq!(r.list[0].name, "B");
        assert_eq!(r.active, 0);
        assert!(!r.closed);
        // Aktiv war ein alter Eintrag, andere bleiben: der erste übrige wird aktiv, nicht geschlossen
        std::fs::write(
            dir.join(FILE),
            r#"{"active":1,"list":[{"kind":"team","path":"b.rdpdb","name":"B"},{"kind":"local","path":"a.db3","name":"A"},{"path":"c.rdpdb","name":"C"}]}"#,
        )
        .unwrap();
        let r = Registry::load(&dir);
        assert_eq!(r.list.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["B", "C"]);
        assert_eq!((r.active, r.closed), (0, false));
        std::fs::write(dir.join(FILE), r#"{"active":0,"list":[{"kind":"local","path":"a.db3","name":"A"}]}"#).unwrap();
        let r = Registry::load(&dir);
        assert!(r.list.is_empty() && r.closed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Eine unlesbare Liste wird nie überschrieben: `save` verweigert, bis sie beiseitegelegt ist,
    /// und ihr Inhalt bleibt dabei erhalten.
    #[test]
    fn unreadable_list_is_kept() {
        let dir = std::env::temp_dir().join(format!("rdpm-reg-broken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Abgeschnitten, leer (Stromausfall) und lesbares JSON mit falschem Aufbau
        for broken in [r#"{"active":0,"list":[{"path":"a.rdpdb""#, "", r#"{"active":0,"list":[{"path":5}]}"#] {
            std::fs::write(dir.join(FILE), broken).unwrap();
            let mut r = Registry::load(&dir);
            assert!(r.closed && r.list.is_empty() && r.unreadable.is_some(), "{broken}");
            r.add(&dir.join("neu.rdpdb"), "Neu", "admin", "", &dir);
            assert!(r.save(&dir).is_err(), "{broken}");
            assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), broken, "unverändert");
            let msg = r.set_aside(&dir).unwrap();
            let kept = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).find(|p| p.to_string_lossy().contains(".defekt-")).unwrap();
            assert!(msg.contains(&kept.display().to_string()), "{msg}");
            assert_eq!(std::fs::read_to_string(&kept).unwrap(), broken);
            r.save(&dir).unwrap();
            assert_eq!(Registry::load(&dir).list.len(), 1);
            assert!(r.set_aside(&dir).is_none(), "nur einmal");
            std::fs::remove_file(kept).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `locked` nennt die gesperrte Datenbank und bleibt beim Speichern erhalten. Ein `true`/`false`
    /// einer Vorabversion gilt als nicht gesperrt, der Rest der Liste bleibt lesbar.
    #[test]
    fn locked_round_trip_and_old_bool() {
        let dir = std::env::temp_dir().join(format!("rdpm-reg-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut r = Registry::default();
        r.add(&dir.join("a.rdpdb"), "A", "admin", "", &dir);
        r.locked = Some(Locked { db_id: "id-a".into(), path: "a.rdpdb".into() });
        r.save(&dir).unwrap();
        assert_eq!(Registry::load(&dir).locked, r.locked);
        for old in ["true", "false"] {
            std::fs::write(dir.join(FILE), format!(r#"{{"active":0,"list":[{{"path":"a.rdpdb","name":"A"}}],"locked":{old}}}"#)).unwrap();
            let back = Registry::load(&dir);
            assert!(back.locked.is_none() && back.list.len() == 1, "{old}");
        }
        r.locked = None;
        r.save(&dir).unwrap();
        assert!(!String::from_utf8(std::fs::read(dir.join(FILE)).unwrap()).unwrap().contains("locked"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Server-Einträge: ein altes `databases.json` ohne `url` lädt, ein Server-Eintrag samt
    /// bestätigtem Fingerabdruck (`known_hosts`) speichert und lädt. Dieselbe Adresse gibt es nur
    /// einmal; Datei-Einträge schreiben kein leeres `url`.
    #[test]
    fn registry_server_entry_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rdpm-reg-srv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), r#"{"active":0,"list":[{"path":"a.rdpdb","name":"A","user":"admin"}]}"#).unwrap();
        let mut r = Registry::load(&dir);
        assert_eq!(r.list.len(), 1);
        assert!(!r.list[0].is_server() && r.list[0].url.is_empty());
        assert!(r.known_hosts.is_empty());
        let url = "https://srv:8444/db/team";
        let i = r.add_server(url, "team", "admin");
        assert_eq!(i, 1);
        assert!(r.list[i].is_server());
        assert_eq!((r.list[i].url.as_str(), r.list[i].name.as_str(), r.list[i].user.as_str()), (url, "team", "admin"));
        assert_eq!(r.add_server(url, "Team", "zweiter"), i, "dieselbe Adresse nicht doppelt");
        assert_eq!((r.list[i].name.as_str(), r.list[i].user.as_str()), ("Team", "zweiter"));
        r.known_hosts.insert("https://srv:8444".into(), "SHA256:AB:CD".into());
        r.save(&dir).unwrap();
        let back = Registry::load(&dir);
        assert_eq!(back, r);
        assert_eq!(back.known_hosts.get("https://srv:8444").map(String::as_str), Some("SHA256:AB:CD"));
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(FILE)).unwrap()).unwrap();
        assert!(json["list"][0].get("url").is_none(), "Datei-Eintrag ohne url: {json}");
        // Ohne bestätigte Fingerabdrücke steht auch keine leere Liste darin
        r.known_hosts.clear();
        r.save(&dir).unwrap();
        assert!(!String::from_utf8(std::fs::read(dir.join(FILE)).unwrap()).unwrap().contains("known_hosts"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Die Datei eines Server-Eintrags ist seine Cache-Kopie im Datenordner.
    #[test]
    fn server_entry_file_is_cache() {
        let dir = Path::new(r"C:\daten");
        let url = "https://srv:8444/db/team";
        let mut r = Registry::default();
        let i = r.add_server(url, "team", "admin");
        let f = r.list[i].file(dir);
        assert_eq!(f, crate::server::remote::cache_path(dir, url));
        assert!(f.starts_with(dir.join("cache")), "{}", f.display());
        assert_eq!(r.find(&f, dir), Some(i));
        // Ein Datei-Eintrag bleibt beim Pfad
        let j = r.add(&dir.join("a.rdpdb"), "A", "", "", dir);
        assert_eq!(r.list[j].file(dir), dir.join("a.rdpdb"));
        assert!(!r.list[j].is_server());
    }

    /// Zuletzt verwendet: nach `last_used` absteigend, ohne die aktive, ohne nie benutzte,
    /// höchstens n. Ohne offene Datenbank zählt die zuletzt aktive mit und lässt sich entfernen.
    #[test]
    fn recent_and_closed() {
        let dir = Path::new(r"C:\rdpm-test");
        let mut r = Registry::default();
        for (i, used) in [10, 0, 30, 20, 50, 40, 60].into_iter().enumerate() {
            let n = r.add(Path::new(&format!("{i}.rdpdb")), "x", "", "", dir);
            r.list[n].last_used = used;
        }
        r.active = 6;
        assert_eq!(r.recent(5), vec![4, 5, 2, 3, 0]);
        assert_eq!(r.recent(2), vec![4, 5]);
        assert!(!r.recent(10).contains(&1), "nie benutzt");
        assert!(!r.remove(6), "aktive bleibt");
        r.closed = true;
        assert_eq!(r.recent(2), vec![6, 4], "ohne offene Datenbank zählt auch die zuletzt aktive");
        assert!(r.remove(6), "ohne offene Datenbank lässt sich jeder Eintrag entfernen");
        assert!(r.active < r.list.len());
        // Ältere databases.json ohne die neuen Felder bleiben lesbar
        let old: Registry = serde_json::from_str(r#"{"active":0,"list":[{"path":"a.rdpdb","name":"A"}]}"#).unwrap();
        assert!(!old.closed && old.list[0].last_used == 0);
        assert!(old.recent(5).is_empty());
    }
}
