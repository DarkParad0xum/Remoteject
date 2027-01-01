//! Wo der Server unter Windows seine Einstellungen, Daten und Startmeldungen hat: als Dienst unter %ProgramData%, sonst im
//! Ordner der exe. Der Server und seine Verwaltung (`manager`) schlagen beide hier nach.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::i18n::{t, tf};
use crate::{conf, edition, owner};

/// Name des Windows-Dienstes
pub const SERVICE: &str = "RemotejectServer";
/// Ordner des Dienstes unter %ProgramData%
pub const FOLDER: &str = "Remoteject-Server";
/// Einstellungsdatei, beim Dienst und neben der exe
pub const CONF: &str = "remoteject-server.conf";
/// Einstellungen, deren Wert ein Pfad ist
const PATHS: [&str; 4] = ["REMOTEJECT_DATA", "REMOTEJECT_TLS_CERT", "REMOTEJECT_TLS_KEY", "REMOTEJECT_CLIENT"];

#[derive(Clone, PartialEq, Debug)]
pub struct Home {
    /// Hier liegen Startmeldungen und, wenn nichts anderes eingestellt ist, `data`
    pub folder: PathBuf,
    pub conf: PathBuf,
    service: bool,
}

impl Home {
    /// Der Dienst. Dazu der frühere Ordner, wenn er wegen seines Besitzers nicht zählt.
    pub fn service() -> (Home, Option<PathBuf>) {
        let program_data = PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into()));
        service_in(&program_data, edition::FORMER, owner::trusted)
    }

    /// Ohne Dienst: alles im Ordner der exe.
    pub fn beside(exe_dir: &Path) -> Home {
        Home { folder: exe_dir.into(), conf: exe_dir.join(CONF), service: false }
    }

    /// Startmeldungen und Fehler
    pub fn log(&self) -> PathBuf {
        self.folder.join(edition::SERVICE_LOG)
    }

    /// Datenordner zum Wert von `REMOTEJECT_DATA`, so wie ihn der Server nimmt.
    pub fn data(&self, value: &str) -> PathBuf {
        if !value.trim().is_empty() {
            return self.folder.join(value.trim());
        }
        let own = self.folder.join("data");
        if self.service || own.exists() {
            return own;
        }
        self.folder.parent().and_then(former_data).and_then(Result::ok).unwrap_or(own)
    }

    /// Inhalt der Einstellungsdatei, ohne Datei `None`.
    pub fn text(&self) -> Result<Option<String>, String> {
        let name = || self.conf.display().to_string();
        let bytes = match std::fs::read(&self.conf) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            r => r.map_err(|e| tf("{} lässt sich nicht lesen: {}", "{} cannot be read: {}", &[&name(), &e.to_string()]))?,
        };
        conf::decode(&bytes).map(Some).map_err(|e| tf("{} lässt sich nicht lesen ({}). Bitte als UTF-8 speichern.", "{} cannot be read ({}). Please save it as UTF-8.", &[&name(), &e]))
    }

    /// Einstellungen und Hinweise auf Zeilen, die nicht zählen.
    pub fn settings(&self) -> Result<(Vec<(String, String)>, Vec<String>), String> {
        let (vars, ignored) = conf::parse(&self.text()?.unwrap_or_default());
        let note = |n: usize| tf("{} Zeile {} zählt nicht (erwartet REMOTEJECT_NAME=Wert).", "{} line {} is ignored (expected REMOTEJECT_NAME=value).", &[&self.conf.display().to_string(), &n.to_string()]);
        Ok((vars, ignored.into_iter().map(note).collect()))
    }

    /// Wie `settings` für einen Server neben seiner exe: was in der Umgebung steht (`set`), geht vor, Pfade gelten ab dem Ordner.
    pub fn settings_below(&self, set: impl Fn(&str) -> bool) -> Result<(Vec<(String, String)>, Vec<String>), String> {
        let (vars, notes) = self.settings()?;
        let vars = vars.into_iter().filter(|(k, _)| !set(&conf::current(k)));
        let full = |(k, v): (String, String)| if !v.is_empty() && PATHS.contains(&conf::current(&k).as_str()) { (k, self.folder.join(v).display().to_string()) } else { (k, v) };
        let mut vars: Vec<(String, String)> = vars.map(full).collect();
        // Auch die Vorgaben der Zertifikatsdateien gelten ab dem Ordner, sobald die Datei sie verlangt
        let here = |name: &str| vars.iter().rev().find(|(k, v)| conf::current(k) == name && !v.trim().is_empty()).map(|(_, v)| v.to_lowercase());
        if here("REMOTEJECT_TLS").as_deref() == Some("files") {
            let missing: Vec<_> = [("REMOTEJECT_TLS_CERT", "cert.pem"), ("REMOTEJECT_TLS_KEY", "key.pem")].into_iter().filter(|(k, _)| !set(k) && here(k).is_none()).collect();
            vars.extend(missing.into_iter().map(|(k, file)| (k.to_string(), self.folder.join(file).display().to_string())));
        }
        Ok((vars, notes))
    }

    /// Nähme der Dienst Einstellungen und Daten an? Ohne Dienst immer.
    pub fn check_owner(&self) -> Result<(), String> {
        if self.service { no_foreign(&[&self.conf, &self.folder.join("data")], owner::trusted) } else { Ok(()) }
    }

    /// Datei, in der alles noch abgeschaltet ist.
    pub fn template(&self) -> String {
        let (head, body) = if self.service { (t(SERVICE_DE, SERVICE_EN), t(BODY_DE, BODY_EN)) } else { (t(BESIDE_DE, BESIDE_EN), t(BODY_DE, BODY_EN)) };
        format!("{head}\n{body}").replace("{log}", edition::SERVICE_LOG).replace("{code}", edition::SETUP_FILE).replace('\n', "\r\n")
    }
}

/// Der Dienst unter `program_data`. Wo unter dem früheren Namen Einstellungen oder Datenbanken liegen und unter dem heutigen
/// noch nicht, bleibt er dort, wenn `trusted` für alles davon gilt.
fn service_in(program_data: &Path, former: Option<(&str, &str)>, trusted: impl Fn(&Path) -> bool) -> (Home, Option<PathBuf>) {
    let at = |(dir, conf): (&str, &str)| Home { folder: program_data.join(dir), conf: program_data.join(dir).join(conf), service: true };
    let used = |h: &Home| h.conf.is_file() || h.folder.join("data").is_dir();
    let now = at((FOLDER, CONF));
    let Some(old) = former.map(at).filter(|old| used(old) && !used(&now)) else { return (now, None) };
    if [&old.folder, &old.conf, &old.folder.join("data")].into_iter().filter(|p| there(p)).all(|p| trusted(p)) {
        (old, None)
    } else {
        (now, Some(old.folder))
    }
}

/// Gibt es `p`? Was sich nicht ansehen lässt, zählt als vorhanden.
fn there(p: &Path) -> bool {
    !matches!(p.symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound)
}

/// Benutzer-MSI unter neuem Namen: Daten im früheren Ordner, der in `parent` danebenliegt. `Err`, wenn er oder etwas darin einem
/// fremden Konto gehört.
pub fn former_data(parent: &Path) -> Option<Result<PathBuf, PathBuf>> {
    let folder = parent.join(edition::FORMER?.0);
    let old = folder.join("data");
    old.is_dir().then(|| if [&folder, &old].into_iter().all(|p| owner::trusted(p)) { Ok(old) } else { Err(old) })
}

/// Vor der ersten Installation kann jedes Konto am PC den Ordner anlegen. Die MSI dichtet ihn ab, was darin lag,
/// gehört aber weiter dem, der es angelegt hat.
pub fn no_foreign(paths: &[&Path], trusted: impl Fn(&Path) -> bool) -> Result<(), String> {
    match paths.iter().filter(|p| there(p)).find(|p| !trusted(p)) {
        Some(p) => Err(tf(
            "{} gehört einem fremden Konto. Stimmt der Inhalt, als Administrator ausführen: icacls \"{}\" /setowner *S-1-5-32-544 /T, sonst löschen. Danach den Dienst starten, nach einer abgebrochenen Installation die MSI noch einmal ausführen.",
            "{} belongs to another account. If its content is right, run as administrator: icacls \"{}\" /setowner *S-1-5-32-544 /T, otherwise delete it. Then start the service, or run the installer again if the installation was cancelled.",
            &[&p.display().to_string(), &p.display().to_string()],
        )),
        None => Ok(()),
    }
}

const SERVICE_DE: &str = "# Einstellungen des Remoteject-Server-Dienstes, eine je Zeile (NAME=Wert), # schaltet ab.
# Bequemer geht es mit der Remoteject-Server-Verwaltung im Startmenü. Nach einer Änderung von Hand den Dienst
# neu starten (als Administrator):
#   Restart-Service RemotejectServer
# Relative Pfade gelten ab diesem Ordner. Startmeldungen und Fehler stehen in {log},
# Datenbanken und Einrichtungscode im Unterordner data.
";

const SERVICE_EN: &str = "# Settings of the Remoteject server service, one per line (NAME=value), # turns a line off.
# The Remoteject Server Manager in the start menu is more convenient. After a change by hand, restart the
# service (as administrator):
#   Restart-Service RemotejectServer
# Relative paths start at this folder. Startup messages and errors are in {log},
# databases and the setup code in the subfolder data.
";

const BESIDE_DE: &str = "# Einstellungen des Remoteject-Servers in diesem Ordner, eine je Zeile (NAME=Wert), # schaltet ab.
# Bequemer geht es mit Remoteject-Server-Manager.exe. Nach einer Änderung von Hand den Server neu starten.
# Umgebungsvariablen mit demselben Namen gehen vor.
# Relative Pfade gelten ab diesem Ordner. Startet die Verwaltung den Server, stehen Startmeldungen und Fehler in {log}.
";

const BESIDE_EN: &str = "# Settings of the Remoteject server in this folder, one per line (NAME=value), # turns a line off.
# Remoteject-Server-Manager.exe is more convenient. Restart the server after a change by hand.
# Environment variables of the same name take precedence.
# Relative paths start at this folder. If the manager starts the server, startup messages and errors are in {log}.
";

const BODY_DE: &str = "# Adresse und Port
#REMOTEJECT_LISTEN=0.0.0.0:8444

# TLS: auto (selbst signiert), files (eigenes Zertifikat, siehe unten) oder off (nur hinter
# einem Reverse-Proxy, der selbst HTTPS macht)
#REMOTEJECT_TLS=auto
# Name im selbst signierten Zertifikat (unter dem die PCs den Server erreichen)
#REMOTEJECT_HOSTNAME=remoteject.example.com
# Bei REMOTEJECT_TLS=files: Zertifikat und Schlüssel im PEM-Format
#REMOTEJECT_TLS_CERT=cert.pem
#REMOTEJECT_TLS_KEY=key.pem

# Neueste Fassungen je Datenbank, die immer bleiben. Dazu kommen je Tag die letzte der vergangenen
# 30 Tage und je Woche die letzte des vergangenen Jahres. 0 hebt keine Fassungen auf.
#REMOTEJECT_KEEP=50

# Gleichzeitige Verbindungen je IP-Adresse (1 bis 1000). Mehr braucht es, wenn sehr viele Benutzer
# über dieselbe Adresse kommen (Terminalserver, Standort hinter NAT). Gilt nicht bei REMOTEJECT_TLS=off.
#REMOTEJECT_PER_IP=100

# Größte Datenbank beim Hochladen in MB (1 bis 512). Eine vorhandene darf immer auf das Doppelte wachsen.
#REMOTEJECT_MAX_UPLOAD_MB=128

# Fester Einrichtungscode statt eines erzeugten (sonst steht er in data\\{code})
#REMOTEJECT_INIT_TOKEN=

# Datenordner (Standard: data in diesem Ordner)
#REMOTEJECT_DATA=data

# Reverse-Proxy: nur von diesen Adressen (IP oder Netz, etwa 10.0.0.5 oder 172.16.0.0/12,
# mehrere durch Komma) zählt X-Forwarded-For für die Begrenzung der Anmeldeversuche
#REMOTEJECT_TRUSTED_PROXY=

# Sprache von Log und Meldungen: de oder en
#REMOTEJECT_LANG=de
";

const BODY_EN: &str = "# Address and port
#REMOTEJECT_LISTEN=0.0.0.0:8444

# TLS: auto (self-signed), files (your own certificate, see below) or off (only behind
# a reverse proxy that does HTTPS itself)
#REMOTEJECT_TLS=auto
# Name in the self-signed certificate (the one the PCs use to reach the server)
#REMOTEJECT_HOSTNAME=remoteject.example.com
# With REMOTEJECT_TLS=files: certificate and key in PEM format
#REMOTEJECT_TLS_CERT=cert.pem
#REMOTEJECT_TLS_KEY=key.pem

# Latest versions of each database that are always kept. On top of that the last one of each day
# for 30 days and the last one of each week for a year. 0 keeps no versions.
#REMOTEJECT_KEEP=50

# Simultaneous connections per IP address (1 to 1000). More is only needed when a lot of users
# share one address (terminal server, site behind NAT). Does not apply with REMOTEJECT_TLS=off.
#REMOTEJECT_PER_IP=100

# Largest database that can be uploaded, in MB (1 to 512). An existing one can always grow to twice its size.
#REMOTEJECT_MAX_UPLOAD_MB=128

# Fixed setup code instead of a generated one (that one is in data\\{code})
#REMOTEJECT_INIT_TOKEN=

# Data folder (default: data in this folder)
#REMOTEJECT_DATA=data

# Reverse proxy: X-Forwarded-For only counts from these addresses (IP or network, such as 10.0.0.5
# or 172.16.0.0/12, several separated by commas) when limiting sign-in attempts
#REMOTEJECT_TRUSTED_PROXY=

# Language of the log and the messages: de or en
#REMOTEJECT_LANG=en
";

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("remoteject-server-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Die MSI legt Dienst und Ordner unter den Namen an, unter denen der Dienst sie erwartet. Ein Server mit Daten
    /// unter dem früheren Namen bleibt dort, bis es im neuen Ordner Einstellungen oder Datenbanken gibt.
    #[test]
    fn data_stays_where_it_was() {
        let wxs = include_str!("../../installer/remoteject-server.wxs");
        assert!(wxs.contains(&format!(r#"<Directory Id="DATAFOLDER" Name="{FOLDER}">"#)));
        assert!(wxs.contains(&format!(r#"Name="{SERVICE}" DisplayName="#)));
        let root = folder("base");
        let former = Some(("Frueher", "frueher.conf"));
        let home = |dir: &str, conf: &str| Home { folder: root.join(dir), conf: root.join(dir).join(conf), service: true };
        let (new, old) = (home("Remoteject-Server", "remoteject-server.conf"), home("Frueher", "frueher.conf"));
        // die MSI hat den neuen Ordner schon angelegt, leer
        std::fs::create_dir_all(&new.folder).unwrap();
        assert_eq!(service_in(&root, former, |_| true), (new.clone(), None));
        std::fs::create_dir_all(old.folder.join("data")).unwrap();
        assert_eq!(service_in(&root, former, |_| true), (old.clone(), None));
        assert_eq!(service_in(&root, former, owner::trusted), (old.clone(), None), "eigener Ordner");
        // Untergeschoben: der Ordner oder etwas darin gehört jemand anderem
        for foreign in [old.folder.clone(), old.folder.join("data")] {
            assert_eq!(service_in(&root, former, |p| p != foreign), (new.clone(), Some(old.folder.clone())));
        }
        assert_eq!(service_in(&root, None, |_| true), (new.clone(), None));
        std::fs::write(&new.conf, "").unwrap();
        assert_eq!(service_in(&root, former, |_| true), (new, None));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn foreign_files_stop_the_service() {
        let d = folder("foreign");
        std::fs::create_dir_all(d.join("data")).unwrap();
        let (conf, data) = (d.join("x.conf"), d.join("data"));
        assert_eq!(no_foreign(&[&conf, &data], owner::trusted), Ok(()), "fehlende Datei, eigener Ordner");
        assert!(no_foreign(&[&conf, &data], |p| p != data).unwrap_err().contains("icacls"));
        assert_eq!(no_foreign(&[&conf, &data], |p| p != conf), Ok(()), "was fehlt, legt der Dienst an");
        std::fs::write(&conf, "").unwrap();
        assert!(no_foreign(&[&conf, &data], |p| p != conf).unwrap_err().starts_with(&conf.display().to_string()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Die Vorlage schaltet nichts ein, eine unlesbare Datei ist ein Fehler, statt still mit Standardwerten zu laufen.
    #[test]
    fn settings_file() {
        let d = folder("conf");
        let h = Home::beside(&d);
        assert_eq!(h.settings(), Ok((vec![], vec![])), "ohne Datei");
        for h in [&h, &Home { service: true, ..h.clone() }] {
            let text = h.template();
            assert!(!text.contains(['{', '}']) && text.contains(edition::SERVICE_LOG), "{text}");
            std::fs::write(&h.conf, text).unwrap();
            assert_eq!(h.settings(), Ok((vec![], vec![])), "Vorlage");
        }
        let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        std::fs::write(&h.conf, utf16("\u{feff}REMOTEJECT_KEEP=7\r\nkaputt")).unwrap();
        let (vars, notes) = h.settings().unwrap();
        assert_eq!(vars, [("REMOTEJECT_KEEP".to_string(), "7".to_string())]);
        assert!(notes.len() == 1 && notes[0].contains("Zeile 2"), "{notes:?}");
        std::fs::write(&h.conf, utf16("REMOTEJECT_KEEP=7\r\n")).unwrap();
        assert!(h.settings().unwrap_err().contains("UTF-8"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Neben der exe geht die Umgebung vor, Pfade gelten ab dem Ordner, gleich von wo der Server gestartet wurde.
    #[test]
    fn settings_beside_the_exe() {
        let d = folder("beside");
        let h = Home::beside(&d);
        std::fs::write(&h.conf, "REMOTEJECT_KEEP=7\nREMOTEJECT_PER_IP=9\nREMOTEJECT_DATA=ablage\nREMOTEJECT_TLS_KEY=C:\\x\\k.pem\nREMOTEJECT_TLS_CERT=\n").unwrap();
        let (vars, _) = h.settings_below(|k| k == "REMOTEJECT_KEEP").unwrap();
        let of = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(of("REMOTEJECT_KEEP"), None);
        assert_eq!(of("REMOTEJECT_PER_IP").as_deref(), Some("9"));
        assert_eq!(of("REMOTEJECT_DATA"), Some(d.join("ablage").display().to_string()));
        assert_eq!(of("REMOTEJECT_TLS_CERT").as_deref(), Some(""));
        if cfg!(windows) {
            assert_eq!(of("REMOTEJECT_TLS_KEY").as_deref(), Some("C:\\x\\k.pem"));
        }
        // Die Vorgaben der Zertifikatsdateien auch, aber nur wenn die Datei sie braucht
        std::fs::write(&h.conf, "REMOTEJECT_TLS=Files\nREMOTEJECT_TLS_CERT=\n").unwrap();
        let (vars, _) = h.settings_below(|k| k == "REMOTEJECT_TLS_KEY").unwrap();
        assert_eq!(vars.last().unwrap(), &("REMOTEJECT_TLS_CERT".to_string(), d.join("cert.pem").display().to_string()));
        assert!(!vars.iter().any(|(k, _)| k == "REMOTEJECT_TLS_KEY"), "aus der Umgebung");
        assert_eq!((h.data(" "), h.data("ablage")), (d.join("data"), d.join("ablage")));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Liegt unter dem früheren Namen schon ein Datenordner und hier noch keiner, gilt der.
    #[test]
    fn former_folder_next_to_the_program() {
        let d = folder("former");
        assert_eq!(former_data(&d), None);
        if let Some((name, _)) = edition::FORMER {
            let old = d.join(name).join("data");
            std::fs::create_dir_all(&old).unwrap();
            let h = Home::beside(&d.join("neu"));
            assert_eq!(h.data(""), old);
            std::fs::create_dir_all(h.folder.join("data")).unwrap();
            assert_eq!(h.data(""), h.folder.join("data"));
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
