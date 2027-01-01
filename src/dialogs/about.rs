use crate::app::{App, DialogView};
use crate::i18n::t;
use crate::icons::{self, Glyph};
use crate::ui_util;
use egui::{vec2, RichText};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Help,
    Updates,
    About,
}

pub fn open(app: &mut App, page: Page) {
    match page {
        Page::Help => app.open_dialog(Box::new(TextDlg { id: "help_dlg", title: t("Kurzanleitung", "Quick guide").into(), glyph: Glyph::Help, body: help_text(), size: vec2(640.0, 560.0) })),
        Page::Updates => app.check_for_update(true),
        Page::About => app.open_dialog(Box::new(AboutDlg)),
    }
}

// ---- Textfenster -----------------------------------------------------------------------

enum Block {
    Head(String),
    Text(String),
    /// Zeile mit fettem Begriff links und Erklärung rechts
    Item(String, String),
}

struct TextDlg {
    id: &'static str,
    title: String,
    glyph: Glyph,
    body: Vec<Block>,
    size: egui::Vec2,
}

impl DialogView for TextDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut open = true;
        let mut keep = true;
        let dark = app.dark();
        let blue = app.pal.label_blue;
        ui_util::dialog_window(ctx, self.id, self.glyph, &self.title, self.size, &mut open, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), egui::Sense::hover());
                icons::paint(ui.painter(), r, self.glyph, dark);
                ui.label(RichText::new(self.title.as_str()).size(17.0).color(blue));
            });
            ui.separator();
            let h = (ui.available_height() - 36.0).max(80.0);
            egui::ScrollArea::vertical().max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                for b in &self.body {
                    match b {
                        Block::Head(s) => {
                            ui.add_space(6.0);
                            ui.label(RichText::new(s.as_str()).strong().size(14.0).color(blue));
                        }
                        Block::Text(s) => {
                            ui.label(s.as_str());
                        }
                        Block::Item(k, v) => {
                            ui.horizontal_wrapped(|ui| {
                                ui.add_sized([150.0, 16.0], egui::Label::new(RichText::new(k.as_str()).strong()));
                                ui.label(v.as_str());
                            });
                        }
                    }
                }
            });
            ui.separator();
            ui_util::footer_right(ui, |ui| {
                if ui_util::icon_button(ui, Glyph::Exit, t("Schließen", "Close"), true).clicked() {
                    keep = false;
                }
            });
        });
        keep && open
    }
}

fn h(de: &'static str, en: &'static str) -> Block {
    Block::Head(t(de, en).to_string())
}
fn p(de: &'static str, en: &'static str) -> Block {
    Block::Text(t(de, en).to_string())
}
fn i(k: &str, de: &'static str, en: &'static str) -> Block {
    Block::Item(k.to_string(), t(de, en).to_string())
}

fn help_text() -> Vec<Block> {
    vec![
        h("Verbindungsbaum", "Connection tree"),
        p(
            "Links stehen alle Verbindungen in Ordnern. Doppelklick oder Enter verbindet, das Kontextmenü (rechte Maustaste) bietet Verbinden, Verbinden mit anderen Anmeldedaten, Trennen, Bearbeiten, Kopieren und Löschen, unter Sitzung Abmelden und Verbinden, sobald erreichbar, dazu die externen Anwendungen und unter Weiteres Ping, Wake on LAN und die Desktopverknüpfung. Einträge lassen sich per Drag & Drop in andere Ordner ziehen. Favoriten, Persönlicher Bereich, RustDesk, Remotehilfe und die Verbindungen selbst lassen sich an ihrer Überschrift mit der Maus umsortieren oder über Ansicht > (Abschnitt) > Nach oben und Nach unten.",
            "All connections are listed on the left, grouped in folders. Double click or Enter connects, the context menu (right mouse button) offers connect, connect with other credentials, disconnect, edit, copy and delete, under Session log off and connect once reachable, the external applications, and under More ping, Wake on LAN and the desktop shortcut. Entries can be moved to other folders by drag and drop. Favorites, personal area, RustDesk, remote help and the connections themselves can be reordered by dragging their heading or with View > (section) > Move up and Move down.",
        ),
        h("Verbindungen", "Connections"),
        p(
            "Unterstützt werden RDP, PuTTY/SSH, VNC, Web und externe Anwendungen. Neue Verbindungen und Ordner entstehen über Bearbeiten, die Knöpfe der Toolbar oder das Kontextmenü eines Ordners, jeweils im ausgewählten Ordner. Jede Verbindung öffnet sich als Tab im Dokumentbereich; je nach Einstellung auch als eigenes Fenster oder im Vollbild.",
            "RDP, PuTTY/SSH, VNC, web and external applications are supported. New connections and folders are created via Edit, the toolbar buttons or the context menu of a folder, each in the selected folder. Each connection opens as a tab in the document area, or depending on the settings as its own window or in full screen.",
        ),
        h("Screenshot", "Screenshot"),
        p(
            "Der Knopf Screenshot speichert die ganze Sitzung in den Ordner aus Optionen > Einstellungen > Screenshot. Der Pfeil daneben nimmt nur einen Ausschnitt auf oder kopiert die ganze Sitzung in die Zwischenablage. Im Ausschnitt: Rahmen aufziehen, Enter speichert, Strg+C kopiert, Esc bricht ab.",
            "The Screenshot button saves the whole session to the folder set under Options > Settings > Screenshot. The arrow next to it captures only a section or copies the whole session to the clipboard. In the section view: drag a frame, Enter saves, Ctrl+C copies, Esc cancels.",
        ),
        h("Konto pausieren oder sperren", "Pause or block an account"),
        p(
            "Sicherheit > Benutzerverwaltung, Konto links wählen, Feld Status. Pausiert kann sich ein Konto nur nicht anmelden, Kennwort und Freigaben bleiben. Gesperrt verliert es auch die Freigaben in geschützten Ordnern, danach lässt sich der Datenbankschlüssel erneuern. Verlässt jemand die Firma, ist Gesperrt richtig, danach stehen unter Ausscheiden die Übernahme des persönlichen Bereichs und das Entfernen.",
            "Security > User management, pick the account on the left, field Status. A paused account only cannot sign in, its password and access rights stay. A blocked account also loses its access rights in protected folders, afterwards the database key can be renewed. If someone leaves the company, use Blocked, then Leaving offers taking over the personal area and removing the account.",
        ),
        h("Änderungsprotokoll", "Changelog"),
        p(
            "Sicherheit > Änderungsprotokoll zeigt Administratoren, wer wann was an der gemeinsamen Datenbank geändert hat, mit Filter nach Zeitraum, Benutzer, Art und Text. Es nennt Einträge und geänderte Felder, aber keine Werte oder Kennwörter (nur bei einer Umbenennung den alten Namen). Wer sich wohin verbunden hat, steht dort nicht.",
            "Security > Changelog tells administrators who changed what in the shared database and when, with filters for period, user, type and text. It names entries and changed fields, but no values or passwords (only the old name after renaming). It does not record who connected where.",
        ),
        h("RustDesk", "RustDesk"),
        p(
            "Adressbücher und Geräteliste eines RustDesk Server Pro stehen als eigener Abschnitt im Verbindungsbaum. Adresse und Token (Adressbuch-Berechtigung: Read-only, für die Geräteliste dazu Geräte: Read-only) trägt jeder für sein Konto unter Optionen > Einstellungen > Programme > RustDesk ein. Doppelklick startet die Sitzung im installierten RustDesk. Ein Gerät aus der Geräteliste lässt sich auf ein Adressbuch ziehen oder per Rechtsklick aufnehmen (Adressbuch-Berechtigung: Read and write). Prüft der RustDesk-Server Zugriffsrechte, muss RustDesk auf diesem PC angemeldet sein.",
            "Address books and device list of a RustDesk Server Pro appear as a section of their own in the connection tree. Everyone enters address and token (address book permission: Read-only, for the device list also devices: Read-only) for their own account under Options > Settings > Programs > RustDesk. Double click starts the session in the installed RustDesk. A device from the device list can be dragged onto an address book or added by right click (address book permission: Read and write). If the RustDesk server checks access rights, RustDesk must be signed in on this PC.",
        ),
        h("Remotehilfe", "Remote help"),
        p(
            "Computer aus dem Active Directory als eigener Abschnitt im Verbindungsbaum (Ansicht > Remotehilfe > Anzeigen), für die Remoteunterstützung von Windows. Die OUs trägt ein Administrator unter Optionen > Datenbank-Einstellungen > Remotehilfe ein. Vor dem PC-Namen steht der angemeldete Benutzer, soweit dein Windows-Konto ihn abfragen darf, und der Monitor ist grün: Dort kann jemand zustimmen. Nicht erreichbare Computer sind blass. Das gilt für aufgeklappte Ordner. Doppelklick bietet die Remoteunterstützung an, am anderen Computer muss jemand zustimmen. Ist dieser PC nicht in der Domäne, etwa zu Hause über VPN, trag unter Optionen > Einstellungen > Programme > Remotehilfe dein AD-Konto ein.",
            "Computers from Active Directory as a section of their own in the connection tree (View > Remote help > Show), for Windows Remote Assistance. An administrator enters the OUs under Options > Database settings > Remote help. The signed-in user is shown in front of the host name if your Windows account may query it, and the monitor is green: somebody there can agree. Computers that cannot be reached are pale. This applies to expanded folders. Double click offers remote assistance, somebody at the other computer has to agree. If this PC is not in the domain, for example at home via VPN, enter your AD account under Options > Settings > Programs > Remote help.",
        ),
        h("Vererbung", "Inheritance"),
        p(
            "Einstellungen und Anmeldedaten können an der Verbindung selbst eingegeben, aus einer Gruppe (Optionen > Gruppeneinstellungen / Gruppenanmeldedaten) gewählt oder geerbt werden. Im Fenster der Gruppen steht links der Baum aus Verbindungsarten und Gruppen, rechts lassen sich die Felder sofort ändern, darunter steht, welche Ordner und Verbindungen die Gruppe benutzen. Beim Erben gilt der nächste übergeordnete Ordner, dem eine passende Gruppe für das Protokoll zugeordnet ist. Externe Anwendungen vor und nach dem Verbinden werden von allen Ordnern gesammelt. Bei Webverbindungen lassen sich die Formularfelder je Verbindung überstimmen (Bearbeiten > Anmeldedaten > Eigene Formularfelder), Benutzer, Kennwort und OTP kommen weiter aus der Gruppe.",
            "Settings and credentials can be entered on the connection itself, chosen from a group (Options > Group settings / Group credentials) or inherited. The group window has a tree of connection types and groups on the left, the fields on the right can be changed at once, below them are the folders and connections that use the group. Inheritance uses the nearest parent folder that has a matching group for the protocol. External applications before and after connecting are collected from all folders. For web connections the form fields can be overridden per connection (Edit > Credentials > Own form fields), user, password and OTP still come from the group.",
        ),
        h("Einstellungen", "Settings"),
        p(
            "Optionen > Einstellungen enthält alles auf Seiten: Start, LiveUpdate, automatische Sicherung, automatisches Sperren, Verbindungen, Quick Connect, die eigene RDP-Anzeige, Pfade zu Programmen und das Screenshot-Ziel. Das Feld links oben sucht über alle Seiten. Auf jeder Seite steht, ob sie für diesen PC, das eigene Konto oder die ganze Datenbank gilt. Themes, Schrift, Sprache und Leisten stehen im Menü Ansicht.",
            "Options > Settings holds everything on pages: start, LiveUpdate, automatic backup, automatic locking, connections, Quick Connect, the own RDP display, paths to programs and the screenshot target. The box at the top left searches all pages. Every page says whether it applies to this PC, the own account or the whole database. Themes, font, language and bars are in the View menu.",
        ),
        p(
            "Ansicht > Toolbar (auch im Kontextmenü der Toolbar) blendet sie oder nur ihre Beschriftung aus und stellt die Größe ein: Klein, Mittel oder Groß. Toolbar anpassen legt fest, welche Einträge sie zeigt und in welcher Reihenfolge; Standard stellt den Zustand ab Werk wieder her. Das gilt wie das Menü Ansicht für alle Datenbanken.",
            "View > Toolbar (also in the context menu of the toolbar) hides it or just its labels and sets its size: small, medium or large. Customize toolbar sets which entries it shows and in which order; Standard restores the factory state. Like the View menu, this applies to all databases.",
        ),
        h("Quick Connect", "Quick Connect"),
        p(
            "Ziel in das Feld Quick Connect der Toolbar eingeben und Enter drücken oder Verbinden klicken. Art, Einstellungen und Anmeldedaten kommen aus den Einstellungen; steht dort \"Fragen\", erscheint eine Rückfrage. Die letzten Ziele bleiben als Verlauf erhalten.",
            "Enter a target in the Quick Connect box of the toolbar and press Enter or click Connect. Type, settings and credentials come from the settings; if they are set to \"Ask\", a prompt appears. Recent targets are kept as history.",
        ),
        h("Tastenkürzel", "Keyboard shortcuts"),
        i("Enter", "Ausgewählte Verbindung öffnen", "Open the selected connection"),
        i("F2", "Eintrag umbenennen", "Rename entry"),
        i("Entf", "Eintrag löschen (wiederherstellbar über Bearbeiten > Einträge wiederherstellen)", "Delete entry (restorable via Edit > Restore entries)"),
        i(t("Strg+Z", "Ctrl+Z"), "Löschen rückgängig machen", "Undo delete"),
        i(t("Strg+C / Strg+V", "Ctrl+C / Ctrl+V"), "Verbindung kopieren und im ausgewählten Ordner einfügen", "Copy connection and paste it into the selected folder"),
        i(t("Strg+D", "Ctrl+D"), "Verbindung duplizieren", "Duplicate connection"),
        i(t("Strg+Hoch", "Ctrl+Up"), "Eintrag nach oben (manuelle Sortierung)", "Move entry up (manual sorting)"),
        i(t("Strg+Runter", "Ctrl+Down"), "Eintrag nach unten (manuelle Sortierung)", "Move entry down (manual sorting)"),
        i(t("Strg+F", "Ctrl+F"), "Suchfeld", "Search box"),
        i(t("Strg+Tab", "Ctrl+Tab"), "Nächster Tab, mit Umschalt der vorige", "Next tab, with Shift the previous one"),
        i(t("Strg+W", "Ctrl+W"), "Tab schließen", "Close tab"),
        i(t("Strg+S / Esc", "Ctrl+S / Esc"), "Im Dialog: speichern, schließen", "In a dialog: save, close"),
        p(
            "Die Tasten des Baums wirken, wenn der Verbindungsbaum den Fokus hat, nicht in Textfeldern, Sitzungen oder Dialogen.",
            "The tree keys work when the connection tree has the focus, not in text boxes, sessions or dialogs.",
        ),
        h("Datenbanken", "Databases"),
        p(
            "Verbindungen liegen in verschlüsselten Datenbankdateien (.rdpdb). Datei > Neue Datenbank legt eine an: Konto, Kennwort und auf Wunsch eine Schlüsseldatei. Ohne Kennwort (bzw. Schlüsseldatei) kommt niemand mehr an die Daten. Mehrere Datenbanken stehen in Datei > Datenbankliste.",
            "Connections are stored in encrypted database files (.rdpdb). File > New database creates one: account, password and optionally a key file. Without the password (or key file) nobody can get at the data. Several databases are listed in File > Database list.",
        ),
        p(
            "\"Auf diesem PC merken\" öffnet die Datenbank an diesem PC für diesen Windows-Benutzer ohne Kennwortabfrage. Auf anderen PCs wird weiter nach dem Kennwort gefragt.",
            "\"Remember on this PC\" opens the database on this PC for this Windows user without asking for the password. Other PCs keep asking for the password.",
        ),
        p(
            "Datei > Sperren (auch automatisch nach Leerlauf) verlangt zum Entsperren immer das Kennwort, auch bei einer gemerkten Datenbank und auch nach einem Neustart des Programms.",
            "File > Lock (also automatically when idle) always asks for the password to unlock, even for a remembered database and even after the program is restarted.",
        ),
        p(
            "\"Auf diesem PC merken\" macht die Sperre zu einer Bildschirmsperre gegen Fremde am entsperrten PC, nicht gegen jemanden mit Zugriff auf das eigene Windows-Konto: wer das hat, kommt auch an den gemerkten Schlüssel.",
            "\"Remember on this PC\" makes the lock a screen lock against others at the unlocked PC, not against someone with access to your own Windows account: whoever has that can also get at the remembered key.",
        ),
        p(
            "Datei > Backup sichert die Datenbank als Zip. Wiederherstellen ersetzt die offene Datenbank durch ihre Sicherung; die Sicherung einer anderen Datenbank aus der Liste wird dort wiederhergestellt, eine Sicherung einer Datenbank, die nicht in der Liste steht, lässt sich als eigene Datenbank aufnehmen (auch ohne offene Datenbank). Die automatische Sicherung beim Beenden und Schließen hält für jede Datenbank einen eigenen Satz. Optionen > Datenbank-Einstellungen > Wartung > Datenbank prüfen prüft das Protokoll und die Datei.",
            "File > Backup saves the database as a zip. Restore replaces the open database with its backup; a backup of another database from the list is restored there, a backup of a database that is not in the list can be added as a separate database (also without an open database). The automatic backup on exit and on closing keeps a separate set for each database. Options > Database settings > Maintenance > Check database verifies the log and the file.",
        ),
        p(
            "Der Datenordner (portabel im Ordner data neben der exe oder im Benutzerprofil) enthält die Liste der Datenbanken und je Datenbank die eigenen Einstellungen.",
            "The data folder (portable in the folder data next to the exe or in the user profile) holds the list of databases and the personal settings for each database.",
        ),
        h("Datenbanken auf dem Server", "Databases on the server"),
        p(
            "Datei > Datenbank auf Server öffnen nimmt eine Datenbank vom Remoteject-Server in die Liste auf: Server-Adresse, Name der Datenbank und Konto, danach das Kennwort wie bei einer Datei. Den Port nur angeben, wenn kein Reverse-Proxy davor sitzt (Standardport des Servers: 8444). Beim ersten Verbinden den Fingerabdruck mit dem aus dem Server-Log vergleichen.",
            "File > Open database on server adds a database from the Remoteject server to the list: server address, database name and account, then the password as for a file. Only give a port if no reverse proxy sits in front (default port of the server: 8444). On the first connection, compare the fingerprint with the one in the server log.",
        ),
        p(
            "Datei > Auf Server umziehen lädt die offene Datenbankdatei mit dem Einrichtungscode des Servers hoch (nur Administratoren) und öffnet sie danach vom Server. Die bisherige Datei bleibt unverändert liegen, Änderungen darin landen nicht mehr auf dem Server.",
            "File > Move to server uploads the open database file with the setup code of the server (administrators only) and then opens it from the server. The previous file stays unchanged, changes made there no longer reach the server.",
        ),
        p(
            "Ist der Server nicht erreichbar, öffnet die Datenbank nur lesend aus der Kopie auf diesem PC (Hinweis im Fenstertitel und in der Statusleiste). Sobald der Server wieder da ist, lässt sie sich ohne Neustart wieder ändern.",
            "If the server cannot be reached, the database opens read-only from the copy on this PC (note in the window title and status bar). As soon as the server is back, it can be changed again without restarting.",
        ),
        h("Updates", "Updates"),
        p(
            "Remoteject sucht bei jedem Start nach einer neuen Version, über Hilfe > Nach Updates suchen auch jederzeit. Unter Optionen > Einstellungen > Allgemein > LiveUpdate lässt sich die automatische Suche für diesen PC abschalten und eine eigene Adresse für die Releases eintragen. Jede neue Version ist vom Herausgeber signiert und wird vor dem Installieren geprüft. Angeboten wird nie eine Version, die neuer ist als einer der Remoteject-Server in der Datenbankliste; ist einer nicht erreichbar, gibt es diesmal kein Angebot. Liegt die Datenbank auf einem Remoteject-Server, kommt die neue Version von dort, das schaltet ein Administrator unter Optionen > Datenbank-Einstellungen > Update-Dienst für alle ab.",
            "Remoteject looks for a new version on every start, and at any time via Help > Check for updates. Under Options > Settings > General > LiveUpdate the automatic check can be switched off for this PC and an own address for the releases can be entered. Every new version is signed by the publisher and checked before it is installed. A version newer than one of the Remoteject servers in the database list is never offered; if one of them cannot be reached, there is no offer this time. If the database is on a Remoteject server, the new version comes from there, an administrator can turn this off for everyone under Options > Database settings > Update service.",
        ),
        p(
            "Portabel und mit der user.msi wird die Programmdatei ausgetauscht. Neu gestartet wird erst auf Nachfrage, weil dabei alle offenen Verbindungen getrennt werden. Mit der system.msi (für alle Benutzer) sucht Remoteject nicht von selbst und zeigt neue Versionen nur an, installiert werden sie über die Softwareverteilung.",
            "With the portable version and the user.msi, the program file is replaced. The restart only happens when confirmed, because it disconnects all open connections. With the system.msi (for all users), Remoteject does not look by itself and only shows new versions, they are installed through software distribution.",
        ),
    ]
}

// ---- Über ------------------------------------------------------------------------------

struct AboutDlg;

impl DialogView for AboutDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let mut open = true;
        let folder = crate::winutil::data_dir().display().to_string();
        let place = if crate::winutil::data_dir() == crate::winutil::portable_dir() {
            t("Portabel, die Daten liegen neben dem Programm.", "Portable, the data is stored next to the program.")
        } else {
            t("Die Daten liegen im Benutzerprofil.", "The data is stored in the user profile.")
        };
        let database = app.db.location();
        let account = app.db.file().map(|f| {
            let me = f.me();
            format!("{} ({}), {}", me.username, me.display_name, me.role.label())
        });
        let row = |name: &str, value: &str| format!("{name}: {value}");
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
        let details = [
            Some(row(t("Programm", "Program"), &exe)),
            Some(row(t("Datenordner", "Data folder"), &folder)),
            Some(row(t("Datenbank", "Database"), &database)),
            account.as_deref().map(|a| row(t("Konto", "Account"), a)),
            Some(t("VNC: noVNC 1.7.0, unverändert, Quelltext:", "VNC: noVNC 1.7.0, unmodified, source code:").into()),
            Some("https://github.com/novnc/noVNC/tree/v1.7.0".into()),
        ];
        let facts = frameject::about::Facts {
            name: "Remoteject".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            built: chrono::NaiveDate::parse_from_str(env!("REMOTEJECT_BUILD_DATE"), "%Y-%m-%d").map_or_else(|_| String::new(), |d| d.format(crate::i18n::date_format()).to_string()),
            lines: vec![t("RDP, SSH, VNC, Web, Dateitransfer", "RDP, SSH, VNC, web, file transfer").into()],
            details: details.into_iter().flatten().collect(),
            licenses: LICENSES.into(),
        };
        let mut about = std::mem::take(&mut app.about);
        about.show(ctx, &mut open, &facts, |ui| {
            ui.label(t("Datenordner", "Data folder"));
            if ui.add(egui::Link::new(&folder)).on_hover_text(t("Ordner öffnen", "Open folder")).clicked() {
                let _ = crate::winutil::shell_execute(&folder, "", "", false, true);
            }
            ui.label(RichText::new(place).weak());
            ui.add_space(6.0);
            ui.add(egui::Label::new(&database).truncate()).on_hover_text(&database);
            if let Some(a) = &account {
                ui.label(RichText::new(a).weak());
            }
        });
        app.about = about;
        open
    }
}

/// Lizenzen von noVNC und aller Rust-Pakete, aus tools/licenses.py.
const LICENSES: &str = include_str!("../../assets/LICENSES.txt");

#[cfg(test)]
mod tests {
    use sha2::Digest;

    /// Nach jeder Änderung an Cargo.lock gehört tools/licenses.py aufgerufen.
    #[test]
    fn licenses_match_the_packages() {
        let own = ["remoteject", "remoteject-server", "remoteject-server-manager", "transfer-core", "frameject"];
        let lock = include_str!("../../Cargo.lock").replace("\r\n", "\n");
        let value = |l: &str, key: &str| l.strip_prefix(key).map(|v| v.trim_matches('"').to_string());
        let mut lines = lock.lines();
        let mut list = String::new();
        while let Some(line) = lines.next() {
            if let Some(name) = value(line, "name = ") {
                let version = value(lines.next().unwrap(), "version = ").unwrap();
                if !own.contains(&name.as_str()) {
                    list += &format!("{name} {version}\n");
                }
            }
        }
        let hash: String = sha2::Sha256::digest(list.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(include_str!("../../tools/licenses.stamp").trim(), hash, "tools/licenses.py aufrufen");
    }
}
